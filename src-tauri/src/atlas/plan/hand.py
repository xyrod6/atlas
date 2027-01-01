"""Atlas's fast hand: picks the element to click, on this Mac, in tens of milliseconds.

Started by Atlas (plan/hand.rs) with the folder of its model, in MLX form and with an atlas.json. One JSON object per
line:
  in   {"id": 1, "app": "Mail", "task": "answer this email", "els": [["AXButton", "Reply"], ...]}
  out  {"ready": true} once, then {"id": 1, "pick": 0, "p": 0.99, "sure": 0.86, "ms": 41}
`pick` is an index into `els`, or null when nothing fits. `sure` is the least `p` to act on. It ends when stdin closes
(Atlas quit or died) or after IDLE_S without a request, which gives its memory back.

The model may also know whole tasks: its atlas.json has "steps", the least `p` for a step (0.95 to 0.999, else
0.95 is taken), and the ready line tells it. With "commands": true it was trained on the questions that also offer menu
commands and keys, and the ready line says so. With "gaps": true it was also trained on histories with the line "did
something else here", for a step of the planner's that has no words; the ready line says that too, and only then is it
asked after such a step. With "effects": true it was trained on histories where a step that did nothing ends with
" - nothing changed", said likewise.
With "menus": true it was trained on questions that also offer menu entries without a shortcut, said likewise.
With "form": 2 its questions said what is selected and how many controls got no letter, said likewise; without, form 1.
With "top": true they had the request and what was done above the list too, said likewise.
With "selection": true they said above the list what is selected in the text with the cursor, said likewise.
With "ends": true it says reliably when a task is over, so the planner does not look first, said likewise.
It then answers two more kinds of request, whose whole text comes from plan/steps.rs:
  in   {"id": 2, "step": "App: Contacts\nA AXButton ...", "n": 12}     n controls are offered, A to L
  out  {"id": 2, "pick": 3, "p": 0.99, "all": [...], "ms": 16}     or "done" (everything asked is), or "planner" (not
       for this model); "all" has the probability of each of the n controls, then of "done" and of "planner"
  in   {"id": 3, "write": "Request: ..."}
  out  {"id": 3, "text": "Emma", "ms": 60}     null when it goes on after WRITES tokens
With "top": 5 in a request (Atlas does that only while it traces) the answer also has "top": the five most likely of
what was scored, `[[pick, p], ...]`, from the same run of the model.

The questions are the ones the model was trained on: do not reword them.
"""
import json
import os
import select
import sys
import time
import traceback

IDLE_S = 1800
IDS = [chr(c) for c in range(65, 91)] + [chr(c) for c in range(97, 123) if chr(c) != "n"]
OWN = "atlas.json"
KNOWS = ("commands", "gaps", "effects", "menus", "top", "selection", "ends")
WRITES = 24  # tokens of a text to type, at most


def rows(els):
    return "\n".join(f'{IDS[i]} {r} "{" ".join(l.split())[:60]}"' for i, (r, l) in enumerate(els))


def best(p, names, k):
    """The `k` most likely of the answers `names`, by the probabilities `p` that are there already."""
    order = sorted(range(len(p)), key=p.__getitem__, reverse=True)[:k]
    return [[names[i], round(p[i], 6)] for i in order]


class Hand:
    """One question, one letter for an answer. The model was trained to say none for a near miss. Its atlas.json holds
    what was measured for it and what it was trained on, e.g. {"sure": 0.86, "steps": 0.95, "commands": true}."""

    def __init__(self, path):
        with open(os.path.join(path, OWN)) as f:
            limits = json.load(f)
        self.sure = float(limits["sure"])
        if not 0.5 <= self.sure <= 1:
            raise ValueError("sure")
        self.steps = None
        if "steps" in limits:
            steps = limits["steps"]
            # Measured for this model; never less than what all of them need (`steps_limit` in hand.rs).
            known = isinstance(steps, (int, float)) and 0.95 <= steps <= 0.999
            self.steps = steps if known else 0.95
        self.form = limits.get("form", 1)
        self.knows = [k for k in KNOWS if limits.get(k) is True]
        self.seen = None  # of the last pick or step: the probabilities and what each stands for, for `best`
        self.load(path)

    def load(self, path):
        import mlx.core as mx
        from mlx_lm import load

        self.mx = mx
        mx.set_cache_limit(256 * 1024**2)
        self.model, self.tok = load(path)
        self.ids = [self.tok.encode(s, add_special_tokens=False)[0] for s in IDS]
        self.none = self.tok.encode("none", add_special_tokens=False)[0]
        text = self.model.language_model
        self.body = text.model
        self.head = text.model.embed_tokens.as_linear if text.args.tie_word_embeddings else text.lm_head

    def answer(self, app, task, els):
        clean = [(r, l.replace("<|", " ").replace("|>", " ")) for r, l in els]
        where = list(range(len(clean)))
        if len(where) > len(IDS):
            # The best few of every part meet in a last round, as many of each as fit.
            parts = -(-len(clean) // len(IDS))
            keep = max(1, min(8, len(IDS) // parts))
            best = []
            for at in range(0, len(clean), len(IDS)):
                part = where[at : at + len(IDS)]
                p = self.picks(app, [clean[i] for i in part], task)
                best += [i for _, i in sorted(zip(p, part), reverse=True)[:keep]]
            where = sorted(best[: len(IDS)])
        if not where:
            return {"pick": None, "p": 0.0, "sure": self.sure}
        p = self.picks(app, [clean[i] for i in where], task)
        self.seen = (p, [*where, None])
        a = max(range(len(p)), key=p.__getitem__)
        return {"pick": None if a == len(where) else where[a], "p": p[a], "sure": self.sure}

    def picks(self, app, els, task):
        # Words of the user are data: no turn marker of theirs may end the turn.
        ask = " ".join(task.replace("<|", " ").replace("|>", " ").split())
        text = f"App: {app or 'unknown'}\n{rows(els)}\nWhich one does this? Answer with its letter, or none.\n{ask}"
        return self.share(self.turn(text), self.ids[: len(els)] + [self.none])

    def turn(self, text):
        chat = [{"role": "user", "content": text}]
        whole = self.tok.apply_chat_template(chat, tokenize=False, add_generation_prompt=True, enable_thinking=False)
        return self.tok.encode(whole, add_special_tokens=False)

    def chat(self, text):
        # Words of the user and the screen are data here too.
        return self.turn(text.replace("<|", " ").replace("|>", " "))

    def last(self, toks):
        """The scores of every token as the next one."""
        return self.head(self.body(self.mx.array([toks]))[:, -1])[0]

    def share(self, toks, targets):
        """How likely each of `targets` is the next token, among them."""
        mx = self.mx
        return mx.softmax(self.last(toks)[mx.array(targets)].astype(mx.float32)).tolist()

    def step(self, text, n):
        ends = [self.tok.encode(s, add_special_tokens=False)[0] for s in "10"]
        p = self.share(self.chat(text), self.ids[:n] + ends)
        a = max(range(len(p)), key=p.__getitem__)
        self.seen = (p, [*range(n), "done", "planner"])
        return {"pick": a if a < n else ("done", "planner")[a - n], "p": p[a], "all": [round(x, 6) for x in p]}

    def write(self, text):
        toks, out = self.chat(text), []
        while len(out) < WRITES:
            t = int(self.last(toks + out).argmax().item())
            if t == self.tok.eos_token_id:
                return {"text": self.tok.decode(out)}
            out.append(t)
        return {"text": None}  # cut off: half a text is none


def told(e):
    """What went wrong, for the log: never the message, which may hold what the user said or the screen shows."""
    at = traceback.extract_tb(e.__traceback__)[-1]
    print(f"{type(e).__name__} at {os.path.basename(at.filename)}:{at.lineno}", file=sys.stderr, flush=True)


def main():
    # Anything a library prints, native ones too, must not land between the answers.
    out = os.fdopen(os.dup(1), "w")
    os.dup2(2, 1)
    say = lambda o: (out.write(json.dumps(o) + "\n"), out.flush())
    hand = Hand(sys.argv[1])
    hand.answer("Finder", "open help", [("AXButton", "Help")])  # warms it up
    ready = {"ready": True} if hand.steps is None else {"ready": True, "steps": hand.steps}
    form = {"form": hand.form} if hand.form != 1 else {}
    say({**ready, **{k: True for k in hand.knows}, **form})
    failed = 0
    while select.select([sys.stdin], [], [], IDLE_S)[0]:
        line = sys.stdin.readline()
        if not line:
            return
        t = time.perf_counter()
        req = json.loads(line)
        hand.seen = None
        try:
            if "step" in req:
                ans = hand.step(req["step"], req["n"])
            elif "write" in req:
                ans = hand.write(req["write"])
            else:
                ans = hand.answer(req["app"], req["task"], req["els"])
            failed = 0
        except Exception as e:  # more than the model can read, for one: the planner looks
            told(e)
            failed += 1
            if failed == 3:  # it is the engine: Atlas starts another
                raise
            ans = {"pick": None, "p": 0.0}
        if req.get("top") and hand.seen:  # asked only while Atlas traces
            ans["top"] = best(*hand.seen, req["top"])
        say({"id": req["id"], **ans, "ms": round((time.perf_counter() - t) * 1000)})


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        told(e)
        sys.exit(1)
