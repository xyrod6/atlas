//! What the person's own words permit. They are the final transcripts of the request and of what was said about it
//! since, oldest first: never text from the screen, a line of the planner or a pick of the small model. A page can
//! write anything but these.
//!
//! In doubt the answer is no, and the gate asks. For a native speaker who checks the lists: a missing verb costs one
//! question, a wrong one sends without one.

use url::Url;

use unicode_normalization::char::is_combining_mark;

use super::hidden::is_hidden;
use super::risky_words::{tokens, Token};
use super::web_apps::is_front_page;

/// Whether `word` is one of `words`, in small letters and without accents.
fn any(word: Option<&Token>, words: &[&str]) -> bool {
    word.is_some_and(|t| words.contains(&t.plain.as_str()))
}

/// The word `back` places before `at`.
fn before(toks: &[Token], at: usize, back: usize) -> Option<&Token> {
    at.checked_sub(back).and_then(|i| toks.get(i))
}

// ---- what was said, sign by sign ----------------------------------------------------------

/// A word or a sign of a text, and whether a space or the end follows it.
struct Bit {
    what: What,
    ends: bool,
}

enum What {
    /// In small letters and without accents.
    Word(String),
    Sign(char),
}

impl Bit {
    fn word(&self) -> Option<&str> {
        match &self.what {
            What::Word(w) => Some(w),
            What::Sign(_) => None,
        }
    }

    /// A word of `list`.
    fn is_in(&self, list: &[&str]) -> bool {
        self.word().is_some_and(|w| list.contains(&w))
    }

    fn is_of(&self, list: &[(&str, &str)]) -> bool {
        self.word()
            .is_some_and(|w| list.iter().any(|(_, l)| *l == w))
    }

    /// A sign of a sentence, which nobody says.
    fn is_soft(&self) -> bool {
        match self.what {
            What::Sign('"' | '\'') => true,
            What::Sign(',' | '.' | ';' | ':' | '!' | '?') => self.ends,
            _ => false,
        }
    }

    fn ends_a_sentence(&self) -> bool {
        self.ends && matches!(self.what, What::Sign('.' | '?' | '!' | ';'))
    }
}

/// `text` in words and signs, as many words as `tokens` finds. Dashes of every length are one.
fn bits(text: &str) -> Vec<Bit> {
    let mut out: Vec<Bit> = Vec::new();
    let mut word = String::new();
    let close = |word: &mut String, out: &mut Vec<Bit>| {
        if let Some(t) = tokens(word).into_iter().next() {
            out.push(Bit {
                what: What::Word(t.plain),
                ends: false,
            });
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() || is_combining_mark(c) || is_hidden(c) {
            word.push(c);
            continue;
        }
        close(&mut word, &mut out);
        if c.is_whitespace() {
            if let Some(last) = out.last_mut() {
                last.ends = true;
            }
            continue;
        }
        let sign = if ('\u{2010}'..='\u{2015}').contains(&c) {
            '-'
        } else {
            c
        };
        out.push(Bit {
            what: What::Sign(sign),
            ends: false,
        });
    }
    close(&mut word, &mut out);
    if let Some(last) = out.last_mut() {
        last.ends = true;
    }
    out
}

/// Words after which something else is said.
#[rustfmt::skip]
const AND_THEN: &[(&str, &str)] = &[
    ("en", "and"), ("en", "then"), ("en", "but"), ("de", "und"), ("de", "dann"), ("fr", "et"), ("fr", "puis"),
    ("es", "luego"), ("it", "poi"), ("pt", "depois"), ("nl", "dan"), ("pl", "potem"), ("hu", "aztan"), ("sv", "och"),
    ("sv", "sedan"), ("da", "og"), ("no", "og"), ("fi", "sitten"), ("cs", "pak"), ("ro", "apoi"), ("el", "και"),
    ("el", "μετα"), ("ru", "потом"), ("uk", "потім"),
];

/// Words of a question, or of a wish to have something explained: what they are about is not wanted done.
#[rustfmt::skip]
const ASKS: &[(&str, &str)] = &[
    ("en", "how"), ("en", "why"), ("en", "what"), ("en", "which"), ("en", "who"), ("en", "whether"), ("en", "explain"),
    ("en", "describe"), ("en", "did"), ("en", "should"), ("en", "mean"), ("en", "means"), ("en", "difference"),
    ("de", "wie"), ("de", "warum"), ("de", "wieso"), ("de", "erklar"), ("de", "erklare"), ("de", "bedeutet"),
    ("fr", "comment"), ("fr", "pourquoi"), ("fr", "explique"), ("es", "como"), ("es", "explica"), ("es", "explicame"),
    ("it", "come"), ("it", "perche"), ("it", "spiega"), ("it", "spiegami"), ("pt", "como"), ("pt", "explica"),
    ("pt", "explique"), ("nl", "hoe"), ("nl", "waarom"), ("nl", "wat"), ("pl", "jak"), ("pl", "dlaczego"),
    ("pl", "wyjasnij"), ("hu", "hogyan"), ("hu", "miert"), ("hu", "magyarazd"), ("sv", "hur"), ("sv", "varfor"),
    ("sv", "forklara"), ("da", "hvordan"), ("da", "hvorfor"), ("da", "forklar"), ("no", "hvordan"), ("no", "hvorfor"),
    ("no", "forklar"), ("fi", "miten"), ("fi", "miksi"), ("fi", "selita"), ("cs", "jak"), ("cs", "proc"),
    ("cs", "vysvetli"), ("ro", "cum"), ("ro", "explica"), ("el", "πως"), ("el", "γιατι"), ("el", "εξηγησε"),
    ("ru", "как"), ("ru", "почему"), ("ru", "объясни"), ("uk", "як"), ("uk", "чому"), ("uk", "поясни"),
];

/// What stands before the bit `at` in its part of the sentence.
fn part_before(all: &[Bit], at: usize) -> &[Bit] {
    let from = all[..at]
        .iter()
        .rposition(|b| b.ends_a_sentence() || b.is_of(AND_THEN));
    &all[from.map_or(0, |i| i + 1)..at]
}

// ---- sending ------------------------------------------------------------------------------

/// Verbs that say: it is to go out. Where one is negated, nothing is.
#[rustfmt::skip]
const SENDS: &[(&str, &str)] = &[
    ("en", "send"), ("en", "resend"), ("en", "submit"), ("en", "publish"),
    ("de", "sende"), ("de", "senden"), ("de", "schick"), ("de", "schicke"), ("de", "schicken"), ("de", "abschicken"),
    ("fr", "envoie"), ("fr", "envoyer"), ("fr", "envoyez"),
    ("es", "envia"), ("es", "enviar"), ("es", "enviale"), ("es", "manda"), ("es", "mandale"), ("es", "mandar"),
    ("it", "invia"), ("it", "inviare"), ("it", "manda"), ("it", "mandare"), ("it", "mandagli"), ("it", "mandale"),
    ("pt", "envia"), ("pt", "envie"), ("pt", "enviar"), ("pt", "manda"), ("pt", "mande"),
    ("nl", "stuur"), ("nl", "sturen"), ("nl", "verstuur"), ("nl", "versturen"), ("nl", "verzend"),
    ("pl", "wyslij"),
    ("hu", "kuldd"), ("hu", "kuldj"), ("hu", "elkuldeni"),
    ("sv", "skicka"),
    ("da", "send"),
    ("no", "send"),
    ("fi", "laheta"),
    ("cs", "posli"), ("cs", "odesli"),
    ("ro", "trimite"),
    ("el", "στειλε"),
    ("ru", "отправь"), ("ru", "отправить"),
    ("uk", "надішли"), ("uk", "відправ"),
];

/// Verbs of telling somebody something: what is written is meant to go out, unless it is only a draft.
#[rustfmt::skip]
const TELLS: &[(&str, &str)] = &[
    ("en", "tell"), ("en", "ask"), ("en", "say"), ("en", "respond"), ("en", "inform"), ("en", "notify"),
    ("en", "thank"), ("en", "congratulate"), ("en", "wish"), ("en", "greet"), ("en", "remind"),
    ("de", "sag"), ("de", "sage"), ("de", "antworte"), ("de", "schreib"), ("de", "schreibe"), ("de", "frag"),
    ("fr", "dis"), ("fr", "reponds"), ("fr", "repondre"), ("fr", "ecris"), ("fr", "previens"),
    ("es", "dile"), ("es", "diles"), ("es", "responde"), ("es", "respondele"), ("es", "contesta"), ("es", "escribele"),
    ("es", "preguntale"), ("es", "avisale"),
    ("it", "digli"), ("it", "dille"), ("it", "rispondi"), ("it", "scrivi"), ("it", "scrivigli"), ("it", "scrivile"),
    ("it", "chiedi"), ("it", "chiedigli"),
    ("pt", "diga"), ("pt", "responde"), ("pt", "responda"), ("pt", "escreve"), ("pt", "escreva"), ("pt", "pergunte"),
    ("nl", "zeg"), ("nl", "beantwoord"), ("nl", "schrijf"), ("nl", "vertel"),
    ("pl", "powiedz"), ("pl", "odpowiedz"), ("pl", "odpisz"), ("pl", "napisz"), ("pl", "zapytaj"),
    ("hu", "mondd"), ("hu", "ird"), ("hu", "irj"), ("hu", "valaszolj"), ("hu", "valaszold"), ("hu", "kerdezd"),
    ("sv", "sag"), ("sv", "svara"), ("sv", "skriv"), ("sv", "beratta"),
    ("da", "skriv"), ("da", "fortæl"), ("da", "spørg"),
    ("no", "skriv"), ("no", "fortell"), ("no", "spør"),
    ("fi", "sano"), ("fi", "vastaa"), ("fi", "kirjoita"), ("fi", "kysy"), ("fi", "kerro"),
    ("cs", "rekni"), ("cs", "odpovez"), ("cs", "napis"), ("cs", "zeptej"),
    ("ro", "spune"), ("ro", "raspunde"), ("ro", "scrie"), ("ro", "intreaba"),
    ("el", "πες"), ("el", "απαντησε"), ("el", "γραψε"), ("el", "ρωτα"),
    ("ru", "скажи"), ("ru", "ответь"), ("ru", "напиши"), ("ru", "спроси"), ("ru", "передаи"),
    ("uk", "скажи"), ("uk", "напиши"), ("uk", "запитаи"), ("uk", "передаи"),
];

/// Said before a verb of its language these turn it into the opposite; those of the second list also shortly after it.
#[rustfmt::skip]
const NOT_BEFORE: &[(&str, &str)] = &[
    ("en", "don"), ("en", "dont"), ("en", "not"), ("en", "never"), ("en", "without"),
    ("de", "nicht"), ("de", "nie"), ("fr", "ne"), ("fr", "pas"), ("fr", "sans"), ("es", "no"), ("es", "sin"),
    ("it", "non"), ("it", "senza"), ("pt", "nao"), ("pt", "sem"), ("nl", "niet"), ("pl", "nie"), ("hu", "ne"),
    ("sv", "inte"), ("da", "ikke"), ("no", "ikke"), ("fi", "ala"), ("cs", "ne"), ("ro", "nu"), ("el", "μην"),
    ("ru", "не"), ("uk", "не"), ("de", "niemals"), ("fr", "jamais"), ("es", "nunca"), ("it", "mai"), ("pt", "nunca"),
    ("nl", "nooit"), ("pl", "nigdy"), ("hu", "soha"), ("sv", "aldrig"), ("da", "aldrig"), ("no", "aldri"),
    ("cs", "nikdy"), ("ro", "niciodata"), ("el", "ποτε"), ("ru", "никогда"), ("uk", "ніколи"),
];
#[rustfmt::skip]
const NOT_AFTER: &[(&str, &str)] = &[
    ("de", "nicht"), ("fr", "pas"), ("nl", "niet"), ("sv", "inte"), ("da", "ikke"), ("no", "ikke"),
];
/// How many words lie between the two at most.
const NEAR: usize = 3;

/// What is only written, to be sent later or never.
const DRAFTS: [&str; 17] = [
    "draft",
    "prepare",
    "entwurf",
    "brouillon",
    "borrador",
    "bozza",
    "rascunho",
    "concept",
    "szkic",
    "piszkozat",
    "utkast",
    "kladde",
    "luonnos",
    "koncept",
    "ciorna",
    "черновик",
    "чернетка",
];

/// "Tell me": the answer is for the person.
#[rustfmt::skip]
const FOR_ME: [&str; 25] = [
    "me", "us", "myself", "mir", "uns", "moi", "nous", "mi", "nos", "ci", "mij", "ons", "nekem", "mig", "oss", "minulle",
    "mne", "nam", "imi", "mie", "μου", "мне", "нам", "мені", "what",
];

/// English words that stand before a noun or a verb that is no request ("the answer", "what did she say").
#[rustfmt::skip]
const NO_REQUEST: [&str; 29] = [
    "the", "a", "an", "this", "that", "my", "his", "her", "their", "our", "your", "last", "first", "s", "she", "he", "it",
    "they", "i", "we", "did", "does", "who", "what", "of", "from", "with", "about", "people",
];

/// English words that are a noun as well: a request only where one begins.
#[rustfmt::skip]
const NOUNS_TOO: [&str; 11] = [
    "answer", "reply", "text", "message", "comment", "post", "email", "mail", "dm", "ping", "forward",
];
#[rustfmt::skip]
const BEGINS: [&str; 20] = [
    "please", "and", "then", "now", "just", "also", "you", "atlas", "ok", "okay", "so", "well", "hey", "yes", "quickly", "or",
    "but", "must", "should", "ll",
];
const WANTS: [&str; 8] = [
    "want", "like", "need", "have", "going", "remember", "try", "about",
];

/// Whether the verb at `at`, of the language `lang`, is turned into its opposite.
fn is_negated(toks: &[Token], at: usize, lang: &str) -> bool {
    let not = |list: &[(&str, &str)], t: &Token| list.contains(&(lang, t.plain.as_str()));
    toks[at.saturating_sub(NEAR)..at]
        .iter()
        .any(|t| not(NOT_BEFORE, t))
        || toks[at + 1..].iter().take(NEAR).any(|t| not(NOT_AFTER, t))
}

/// The languages in which the word at `at` is one of `list`.
fn langs<'a>(
    toks: &[Token],
    at: usize,
    list: &'a [(&'a str, &'a str)],
) -> impl Iterator<Item = &'a str> {
    let word = toks[at].plain.clone();
    list.iter()
        .filter(move |(_, w)| *w == word)
        .map(|(l, _)| *l)
}

/// Whether a request begins at `at`, where an English word may be a noun as well.
fn begins_a_request(toks: &[Token], at: usize) -> bool {
    at == 0
        || any(before(toks, at, 1), &BEGINS)
        || (any(before(toks, at, 1), &["to"]) && any(before(toks, at, 2), &WANTS))
}

/// "Write Kim that ...", "write back", but not "write a list".
fn writes_to_somebody(toks: &[Token], at: usize) -> bool {
    let next = toks.get(at + 1);
    any(next, &["to", "him", "her", "them", "back", "that"])
        || next.is_some_and(|t| t.is_a_name() && t.plain != "i")
}

/// Whether something is to be told to somebody, by the word at `at`.
fn tells(toks: &[Token], at: usize) -> bool {
    let word = toks[at].plain.as_str();
    let for_me = any(toks.get(at + 1), &FOR_ME);
    let asked = !any(before(toks, at, 1), &NO_REQUEST);
    let by_list = langs(toks, at, TELLS).any(|lang| !is_negated(toks, at, lang));
    // "Let Kim know".
    let knows = || toks.iter().skip(at + 2).take(4).any(|t| t.plain == "know");
    let in_english = match word {
        "write" => asked && writes_to_somebody(toks, at),
        "let" => asked && knows(),
        // The French word asks how.
        "comment" => {
            let next = ["that", "on", "under", "with", "to", "there", "back"];
            begins_a_request(toks, at) && any(toks.get(at + 1), &next)
        }
        w if NOUNS_TOO.contains(&w) => begins_a_request(toks, at),
        _ => return by_list && asked && !for_me,
    };
    in_english && !for_me && !is_negated(toks, at, "en")
}

/// Whether the person wants something sent: to somebody, or what is written there.
pub(super) fn asks_to_send(said: &[String]) -> bool {
    // What was said last counts: "no, don't send it" and "okay, send it" are about what was said before.
    let verdict = |text: &String| {
        let toks = tokens(text);
        let all = bits(text);
        let words = (0..all.len()).filter(|i| all[*i].word().is_some());
        // "Show me how to send it".
        let only_asked: Vec<bool> = words
            .map(|i| part_before(&all, i).iter().any(|b| b.is_of(ASKS)))
            .collect();
        let all = || (0..toks.len()).filter(|i| !only_asked[*i]);
        let sends = |not: bool| {
            all().any(|i| {
                // "The send button".
                let asked = not || !any(before(&toks, i, 1), &NO_REQUEST);
                asked && langs(&toks, i, SENDS).any(|lang| is_negated(&toks, i, lang) == not)
            })
        };
        let drafted = toks.iter().any(|t| any(Some(t), &DRAFTS));
        if sends(true) {
            Some(false)
        } else if sends(false) {
            Some(true)
        } else if drafted {
            Some(false)
        } else {
            (all().any(|i| tells(&toks, i)) || presses_return(&toks)).then_some(true)
        }
    };
    said.iter().rev().find_map(verdict).unwrap_or(false)
}

/// Small words that a text may have on top of what the person said: they tell nobody anything. No word is here that
/// turns a sentence into its opposite.
#[rustfmt::skip]
const SMALL: [&str; 74] = [
    "i", "you", "he", "she", "it", "we", "they", "me", "him", "her", "us", "them", "my", "your", "his", "our", "their",
    "am", "is", "are", "was", "were", "be", "been", "will", "would", "can", "could", "have", "has", "had", "do", "does",
    "m", "s", "re", "ll", "ve", "d", "the", "a", "an", "to", "of", "in", "on", "at", "for", "and", "but", "so", "that",
    "this", "there", "here", "just", "hi", "hello", "hey", "dear", "thanks", "thank", "please", "sorry", "ok", "okay",
    "yes", "best", "regards", "with", "if", "whether", "too", "also",
];

/// Numbers up to twelve, which a transcript writes in letters.
const NUMBERS: [&str; 13] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    "eleven", "twelve",
];

/// Whether the person has said what `text` says, small words aside.
pub(super) fn said_text(said: &[String], text: &str) -> bool {
    let said: Vec<Vec<Token>> = said.iter().map(|t| tokens(t)).collect();
    let heard = |w: &str| said.iter().any(|t| spelled(t, w).is_some());
    let number = |w: &str| w.parse().ok().and_then(|n: usize| NUMBERS.get(n).copied());
    let words = tokens(text);
    !words.is_empty()
        && words.iter().all(|t| {
            let w = t.plain.as_str();
            SMALL.contains(&w) || heard(w) || number(w).is_some_and(heard)
        })
}

/// Whether the person has said one of the words of `name`, one that says who or what it is.
pub(super) fn said_one_of(said: &[String], name: &[String]) -> bool {
    let tells = |w: &&String| w.chars().count() > 1 && !is_common(w);
    let spoken = |w: &String| said.iter().flat_map(|t| tokens(t)).any(|t| t.plain == *w);
    name.iter().filter(tells).any(spoken)
}

/// Whether many requests and names have `word`, so that it tells nobody from another.
pub(super) fn is_common(word: &str) -> bool {
    SMALL.contains(&word) || COMMON.contains(&word)
}

/// Whether the person has named somebody to send to: "tell Kim", "a message to Kim".
pub(super) fn names_somebody(said: &[String]) -> bool {
    let verb = |t: &Token| {
        let of = |list: &[(&str, &str)]| list.iter().any(|(_, w)| *w == t.plain);
        of(SENDS)
            || of(TELLS)
            || NOUNS_TOO.contains(&t.plain.as_str())
            || matches!(t.plain.as_str(), "write" | "let" | "to" | "an")
    };
    let somebody = |t: &Token| t.is_a_name() && !is_common(&t.plain);
    said.iter().any(|text| {
        let toks = tokens(text);
        toks.windows(2).any(|w| verb(&w[0]) && somebody(&w[1]))
    })
}

// ---- return -------------------------------------------------------------------------------

#[rustfmt::skip]
const PRESSES: [&str; 22] = [
    "press", "hit", "push", "tap", "druck", "drucke", "appuie", "pulsa", "presiona", "premi", "aperte", "druk", "nacisnij",
    "nyomj", "tryck", "tryk", "trykk", "paina", "stiskni", "apasa", "нажми", "натисни",
];
const RETURN: [&str; 9] = [
    "enter",
    "return",
    "eingabe",
    "eingabetaste",
    "entree",
    "intro",
    "invio",
    "entert",
    "энтер",
];

/// "Press enter".
fn presses_return(toks: &[Token]) -> bool {
    (0..toks.len()).any(|i| {
        any(toks.get(i), &PRESSES)
            && toks[i + 1..]
                .iter()
                .take(NEAR)
                .any(|t| any(Some(t), &RETURN))
            && !is_negated(toks, i, "en")
    })
}

/// Whether the person wants return pressed.
pub(super) fn wants_return(said: &[String]) -> bool {
    said.iter().any(|t| presses_return(&tokens(t)))
}

// ---- commands -----------------------------------------------------------------------------

/// What the signs of a command are called.
#[rustfmt::skip]
const SIGNS: &[(char, &[&str])] = &[
    ('-', &["dash", "minus", "hyphen", "strich", "tiret", "guion", "trattino"]),
    ('/', &["slash", "schragstrich"]), ('.', &["dot", "point", "punkt", "punto", "ponto"]),
    ('=', &["equals", "equal"]), ('%', &["percent"]), ('^', &["caret"]), (':', &["colon"]), (',', &["comma"]),
    ('@', &["at"]), ('_', &["underscore"]), ('+', &["plus"]),
    ('|', &["pipe"]), ('*', &["star", "asterisk"]), ('~', &["tilde"]), (';', &["semicolon"]),
    ('&', &["ampersand"]), ('$', &["dollar"]), ('>', &["greater"]), ('\\', &["backslash"]), ('#', &["hash"]),
];

/// Verbs that say that a command is to run or to be typed.
#[rustfmt::skip]
const RUNS: &[(&str, &str)] = &[
    ("en", "run"), ("en", "execute"), ("en", "type"), ("en", "enter"), ("en", "launch"), ("en", "start"),
    ("de", "fuhre"), ("de", "starte"), ("de", "tippe"), ("fr", "lance"), ("fr", "execute"), ("fr", "tape"),
    ("es", "ejecuta"), ("es", "escribe"), ("it", "esegui"), ("it", "lancia"), ("it", "digita"), ("pt", "execute"),
    ("pt", "digite"), ("nl", "start"), ("nl", "typ"), ("pl", "uruchom"), ("pl", "wykonaj"), ("pl", "wpisz"),
    ("hu", "futtasd"), ("hu", "inditsd"), ("sv", "kor"), ("sv", "starta"), ("sv", "skriv"), ("da", "kør"),
    ("da", "skriv"), ("no", "kjør"), ("no", "skriv"), ("fi", "aja"), ("fi", "suorita"), ("cs", "spust"), ("cs", "napis"),
    ("ro", "ruleaza"), ("ro", "executa"), ("el", "τρεξε"), ("el", "εκτελεσε"), ("ru", "запусти"), ("ru", "выполни"),
    ("ru", "набери"), ("uk", "запусти"), ("uk", "виконаи"), ("uk", "набери"),
];
/// What may stand between such a verb and the command.
const THE_COMMAND: [&str; 9] = [
    "the", "a", "command", "den", "befehl", "la", "commande", "comando", "il",
];
/// What may stand beside a command of one word that is all that was said.
const POLITE: [&str; 9] = [
    "please", "atlas", "hey", "now", "ok", "okay", "bitte", "then", "and",
];
/// English words that deny what comes after them, next to `NOT_BEFORE`.
const DENIES: [&str; 8] = [
    "t", "cannot", "avoid", "skip", "except", "instead", "unless", "stop",
];
/// Said right after a command, or later on, they take it back.
const TAKES_BACK: [&str; 8] = [
    "no", "not", "never", "don", "dont", "stop", "cancel", "nope",
];

/// The place behind the words of `said` that spell `word` and begin at `at` ("l a" is "la").
fn spelled_at(said: &[Token], at: usize, word: &str) -> Option<usize> {
    let mut left = word;
    for (n, t) in said.get(at..)?.iter().enumerate() {
        left = left.strip_prefix(t.plain.as_str())?;
        if left.is_empty() {
            return Some(at + n + 1);
        }
    }
    None
}

/// Where the words that spell `word` begin among `said`, and the place behind them.
fn spelled(said: &[Token], word: &str) -> Option<(usize, usize)> {
    (0..said.len()).find_map(|at| Some((at, spelled_at(said, at, word)?)))
}

/// Whether the person wants `command` run: every word and sign of it was spoken, in this order and with nothing left out
/// in between, as a request and not as a question or as what is not to be done.
pub(super) fn spoke_command(said: &[String], command: &str) -> bool {
    let command = command.trim();
    let wanted = bits(command);
    if wanted.is_empty() || command.contains(['\n', '\r']) {
        return false;
    }
    for text in said.iter().rev() {
        let all = bits(text);
        let as_written = || one_line(text).contains(&one_line(command));
        let spoken = (0..all.len()).any(|at| {
            heard(&all, at, &wanted).is_some_and(|end| is_wanted(&all, at, end, wanted.len() == 1))
        });
        if spoken && (has_clear_spaces(command) || as_written()) {
            return true;
        }
        // What was said after the request takes it back.
        if all
            .iter()
            .any(|b| b.is_in(&TAKES_BACK) || b.is_of(NOT_BEFORE))
        {
            return false;
        }
    }
    false
}

fn one_line(text: &str) -> String {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    words.join(" ")
}

/// Nobody hears where a space is beside a sign: "slash tmp" is `/tmp`, and `/ tmp` is something else. So only the last
/// word of a command may end in a sign, and what joins two commands may stand alone.
fn has_clear_spaces(command: &str) -> bool {
    let mut words = command.split_whitespace().rev();
    words.next();
    words.all(|w| {
        let end = w.trim_end_matches(['"', '\'']);
        end.ends_with(char::is_alphanumeric) || w.chars().all(|c| "|&<>;".contains(c))
    })
}

/// The place behind `wanted` when it is what was said from `at` on.
fn heard(all: &[Bit], at: usize, wanted: &[Bit]) -> Option<usize> {
    let Some(first) = wanted.first() else {
        return Some(at);
    };
    let from = at
        + all[at.min(all.len())..]
            .iter()
            .take_while(|b| b.is_soft())
            .count();
    match &first.what {
        What::Word(word) => {
            // "L a" is "la".
            let (mut left, mut next) = (word.as_str(), from);
            while !left.is_empty() {
                left = left.strip_prefix(all.get(next)?.word()?)?;
                next += 1;
            }
            heard(all, next, &wanted[1..])
        }
        What::Sign('"' | '\'') => heard(all, at, &wanted[1..]),
        What::Sign('-') => {
            let long = matches!(wanted.get(1), Some(b) if matches!(b.what, What::Sign('-')));
            let rest = &wanted[1 + usize::from(long)..];
            let double = all.get(at).is_some_and(|b| b.is_in(&["double"]));
            let from = at + usize::from(double);
            let dash = |at: usize| all.get(at).is_some_and(|b| is_sign(b, '-'));
            if !dash(from) {
                return None;
            }
            let second = (long && dash(from + 1)).then_some(from + 2);
            second
                .and_then(|next| heard(all, next, rest))
                .or_else(|| heard(all, from + 1, rest))
        }
        What::Sign(c) => {
            // "." may be the sign itself, or the end of a sentence with the sign in words after it.
            let at = if all.get(at).is_some_and(|b| is_sign(b, *c)) {
                at
            } else {
                from
            };
            if !all.get(at).is_some_and(|b| is_sign(b, *c)) {
                return None;
            }
            // "Greater than".
            let than = all.get(at + 1).is_some_and(|b| b.is_in(&["than", "sign"]));
            heard(all, at + 1 + usize::from(than), &wanted[1..])
        }
    }
}

/// Whether `bit` is the sign `c` or its name.
fn is_sign(bit: &Bit, c: char) -> bool {
    let names = SIGNS.iter().find(|(s, _)| *s == c).map_or(&[][..], |s| s.1);
    matches!(bit.what, What::Sign(s) if s == c) || bit.is_in(names)
}

/// Whether what was said from `at` to `end` is a request, of `one_word` perhaps, which may be a word like any other.
fn is_wanted(all: &[Bit], at: usize, end: usize, one_word: bool) -> bool {
    let before = part_before(all, at);
    // "No, run it" is no denial, "no lo hagas" is one.
    let denied = before.iter().enumerate().any(|(i, b)| {
        let alone = || matches!(before.get(i + 1), Some(n) if n.is_soft());
        (b.is_of(NOT_BEFORE) && !alone()) || b.is_in(&DENIES)
    });
    let asked_about = before.iter().any(|b| b.is_of(ASKS) || b.is_in(&["about"]));
    let after = &all[end..];
    let mut words = after.iter().skip_while(|b| b.is_soft());
    let next = words.next();
    let taken_back = next.is_some_and(|b| b.is_in(&TAKES_BACK))
        || after.iter().take(NEAR).any(|b| b.is_of(NOT_AFTER));
    // "Dash dash dry run": more of the command was spoken than is there.
    let goes_on = next.is_some_and(|b| ['-', '/', '.', '='].iter().any(|c| is_sign(b, *c)));
    if denied || asked_about || taken_back || goes_on {
        return false;
    }
    let verb = || {
        let mut back = before.iter().rev();
        let b = back.find(|b| !b.is_soft() && !b.is_in(&THE_COMMAND));
        b.is_some_and(|b| b.is_of(RUNS))
    };
    let alone = || {
        let mut rest = all[..at].iter().chain(after);
        rest.all(|b| b.is_soft() || b.is_in(&POLITE))
    };
    !one_word || verb() || alone()
}

/// Verbs for the clipboard, in a request.
#[rustfmt::skip]
const PASTES: &[(&str, &str)] = &[
    ("en", "paste"), ("en", "insert"), ("de", "einfugen"), ("de", "fuge"), ("de", "einsetzen"), ("fr", "colle"),
    ("fr", "coller"), ("es", "pega"), ("es", "pegar"), ("es", "pegalo"), ("it", "incolla"), ("it", "incollalo"),
    ("pt", "cola"), ("pt", "cole"), ("pt", "colar"), ("nl", "plak"), ("pl", "wklej"), ("hu", "illeszd"), ("sv", "klistra"),
    ("da", "indsæt"), ("no", "lim"), ("fi", "liita"), ("cs", "vloz"), ("ro", "lipeste"), ("el", "επικολλησε"),
    ("ru", "вставь"), ("uk", "встав"),
];

/// Words for a picture of the screen.
#[rustfmt::skip]
const PICTURES: &[(&str, &str)] = &[
    ("en", "screenshot"), ("en", "screenshots"), ("en", "screengrab"), ("en", "picture"), ("en", "capture"),
    ("en", "snapshot"), ("en", "image"), ("en", "photo"), ("de", "bildschirmfoto"), ("de", "foto"), ("de", "bild"),
    ("de", "aufnahme"), ("fr", "capture"), ("es", "captura"), ("es", "foto"), ("it", "schermata"), ("it", "foto"),
    ("pt", "captura"), ("pt", "foto"), ("nl", "schermafbeelding"), ("nl", "schermafdruk"), ("nl", "foto"),
    ("pl", "zrzut"), ("hu", "kepernyokep"), ("hu", "kepernyokepet"), ("hu", "kepet"), ("sv", "skarmbild"),
    ("sv", "skarmdump"), ("da", "skærmbillede"), ("no", "skjermbilde"), ("fi", "kuvakaappaus"), ("fi", "kuva"),
    ("cs", "snimek"), ("ro", "captura"), ("el", "στιγμιοτυπο"), ("ru", "скриншот"), ("ru", "снимок"),
    ("uk", "скриншот"), ("uk", "знімок"),
];

/// Whether a word of `list` was said, and not as what is not to be done. What was said last about it counts.
fn wants(said: &[String], list: &[(&str, &str)]) -> bool {
    let verdict = |text: &String| {
        let all = bits(text);
        let at = (0..all.len()).find(|i| {
            all[*i].is_of(list)
                || (all[*i].is_in(&["screen"])
                    && matches!(all.get(i + 1), Some(b) if b.is_in(&["shot"])))
        })?;
        let before = part_before(&all, at);
        Some(
            !before
                .iter()
                .any(|b| b.is_of(NOT_BEFORE) || b.is_in(&DENIES)),
        )
    };
    said.iter().rev().find_map(verdict).unwrap_or(false)
}

/// Whether the person wants the clipboard pasted.
pub(super) fn asks_to_paste(said: &[String]) -> bool {
    wants(said, PASTES)
}

/// Whether the person wants a picture of the screen.
pub(super) fn asks_for_a_picture(said: &[String]) -> bool {
    wants(said, PICTURES)
}

// ---- addresses ----------------------------------------------------------------------------

/// Endings under which everybody gets a name of their own: whose page it is says the part before.
#[rustfmt::skip]
const HOSTS: [&str; 20] = [
    "github.io", "gitlab.io", "pages.dev", "workers.dev", "r2.dev", "vercel.app", "netlify.app", "web.app",
    "firebaseapp.com", "herokuapp.com", "azurewebsites.net", "cloudfront.net", "amazonaws.com", "blogspot.com",
    "wordpress.com", "myshopify.com", "glitch.me", "surge.sh", "trycloudflare.com", "replit.app",
];
/// Endings a well-known name is expected under; with any other it has to be spoken.
#[rustfmt::skip]
const ENDINGS: [&str; 39] = [
    "com", "org", "net", "edu", "gov", "eu", "de", "at", "ch", "fr", "es", "it", "pt", "nl", "be", "lu", "pl", "hu", "se",
    "dk", "no", "fi", "cz", "sk", "ro", "gr", "ru", "ua", "uk", "ie", "us", "ca", "au", "nz", "jp", "in", "br", "mx", "tv",
];

/// The name somebody has registered and its ending: "amazon" and "co.uk".
fn name_of(host: &str) -> Option<(&str, &str)> {
    let shared = HOSTS
        .iter()
        .find(|h| host.strip_suffix(**h).is_some_and(|r| r.ends_with('.')));
    let dots: Vec<usize> = host.match_indices('.').map(|(i, _)| i).collect();
    let ending = match shared {
        Some(h) => host.len() - h.len() - 1,
        None => {
            let last = *dots.last()?;
            let middle = dots.len().checked_sub(2).map(|i| dots[i]);
            let second = middle.map(|m| &host[m + 1..last]);
            let two = host.len() - last == 3
                && matches!(
                    second,
                    Some("co" | "com" | "org" | "net" | "ac" | "gov" | "edu" | "or" | "ne")
                );
            middle.filter(|_| two).unwrap_or(last)
        }
    };
    let name = host[..ending].rsplit('.').next()?;
    Some((name, &host[ending + 1..]))
}

/// Words that many requests have: with them alone no site was named, or somebody could take the address
/// "latestmail.com" and wait for "show me my latest mail".
#[rustfmt::skip]
const COMMON: [&str; 97] = [
    "a", "about", "address", "all", "an", "and", "app", "at", "can", "check", "click", "do", "file", "find", "for",
    "from", "get", "go", "have", "here", "how", "i", "in", "is", "it", "link", "look", "mail", "me", "message", "my",
    "new", "next", "note", "of", "on", "open", "page", "please", "read", "search", "see", "show", "site", "that",
    "the", "then", "there", "this", "to", "up", "want", "web", "website", "what", "when", "where", "who", "will",
    "with", "you", "your", "email", "summarize", "reply", "translate", "invoice", "answer", "send", "write", "call", "time",
    "top", "left", "right", "phone", "screen", "desktop", "computer", "mac", "list", "calendar", "internet", "online",
    "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "today", "tomorrow", "work",
    "account", "table", "form",
];

/// Words before the name of a place to go to ("on Wikipedia"), and those that need a verb of going before them ("go to").
#[rustfmt::skip]
const PLACE: &[(&str, &str)] = &[
    ("en", "on"), ("en", "open"), ("en", "visit"), ("en", "browse"), ("en", "search"), ("en", "use"), ("en", "using"),
    ("en", "check"), ("en", "via"), ("de", "auf"), ("de", "offne"), ("de", "besuche"), ("de", "bei"), ("fr", "sur"),
    ("fr", "ouvre"), ("es", "en"), ("es", "abre"), ("it", "su"), ("it", "apri"), ("pt", "na"), ("pt", "no"), ("pt", "em"),
    ("pt", "abre"), ("nl", "op"), ("nl", "open"), ("pl", "na"), ("pl", "otworz"), ("hu", "nyisd"), ("sv", "pa"),
    ("sv", "oppna"), ("da", "pa"), ("da", "abn"), ("no", "pa"), ("no", "apne"), ("fi", "avaa"), ("cs", "na"),
    ("cs", "otevri"), ("ro", "pe"), ("ro", "deschide"), ("el", "στο"), ("el", "ανοιξε"), ("ru", "на"), ("ru", "открои"),
    ("uk", "на"), ("uk", "відкрии"),
];
const TOWARDS: [&str; 7] = ["to", "zu", "a", "naar", "do", "til", "till"];
#[rustfmt::skip]
const GOES: [&str; 16] = [
    "go", "take", "bring", "get", "head", "navigate", "switch", "geh", "gehe", "va", "ve", "vai", "ga", "przejdz", "ga",
    "gå",
];
const ARTICLES: [&str; 16] = [
    "the", "a", "my", "der", "die", "das", "den", "le", "la", "les", "el", "il", "lo", "de", "het",
    "az",
];

/// Whether the name at `at` is that of a place to go to.
fn is_a_place(toks: &[Token], at: usize) -> bool {
    let of = |t: &Token| PLACE.iter().any(|(_, w)| *w == t.plain);
    let before: Vec<&Token> = toks[..at]
        .iter()
        .rev()
        .skip_while(|t| any(Some(t), &ARTICLES))
        .take(1 + NEAR)
        .collect();
    let Some((last, more)) = before.split_first() else {
        return false;
    };
    of(last) || (any(Some(last), &TOWARDS) && more.iter().any(|t| any(Some(t), &GOES)))
}

/// Addresses of a site that hand on to somebody else what is in them: a form that is sent off, a link to elsewhere.
fn hands_it_on(address: &Url) -> bool {
    let path = address.path().to_lowercase();
    let mut parts = path.split(['/', '.']);
    parts.any(|p| {
        matches!(
            p,
            "formresponse"
                | "redirect"
                | "redir"
                | "l"
                | "url"
                | "out"
                | "away"
                | "goto"
                | "share"
                | "sharer"
                | "intent"
        )
    }) || address.query_pairs().any(|(k, v)| {
        let v = v.to_lowercase();
        k.starts_with("entry.") || v.contains("://") || v.starts_with("//") || v.starts_with("www.")
    })
}

/// Whether the person named the site of `address`, as a place to go to or with its ending.
pub(super) fn names_site(said: &[String], address: &Url) -> bool {
    let Some((name, ending)) = address.domain().and_then(name_of) else {
        return false;
    };
    if hands_it_on(address) {
        return false;
    }
    let plain = |t: &str| -> String { tokens(t).into_iter().map(|t| t.plain).collect() };
    let (name, ending_said) = (plain(name), plain(ending));
    let expected = ending
        .rsplit('.')
        .next()
        .is_some_and(|e| ENDINGS.contains(&e))
        && !HOSTS.contains(&ending)
        && name.chars().count() > 1;
    said.iter().any(|text| {
        let mut toks = tokens(text);
        toks.retain(|t| t.plain != "dot");
        (0..toks.len()).any(|at| {
            let Some(next) = spelled_at(&toks, at, &name) else {
                return false;
            };
            let common = toks[at..next].iter().any(|t| any(Some(t), &COMMON));
            (expected && !common && is_a_place(&toks, at))
                || spelled_at(&toks, next, &ending_said).is_some()
        })
    })
}

/// Names that pages and the parts before the name of a site have everywhere. Up to `MAX_USUAL` of them in an address tell
/// its site next to nothing.
#[rustfmt::skip]
const USUAL: [&str; 50] = [
    "www", "m", "en", "de", "fr", "es", "it", "pt", "nl", "pl", "hu", "sv", "da", "no", "fi", "cs", "ro", "el", "ru", "uk",
    "us", "index", "html", "htm", "php", "home", "start", "news", "help", "contact", "about", "support", "docs", "faq",
    "search", "login", "account", "shop", "store", "products", "blog", "weather", "maps", "map", "downloads", "pricing",
    "jobs", "events", "wiki", "mail",
];
const MAX_USUAL: usize = 4;
/// What a search page calls what is looked for.
const SEARCHED: [&str; 9] = [
    "q",
    "query",
    "search",
    "s",
    "k",
    "p",
    "text",
    "search_query",
    "search_terms",
];

/// Whether `address` can carry something from the screen to its site. The person's own words are nothing of that kind,
/// and neither is the front page of a well-known app.
pub(super) fn carries_data(said: &[String], address: &Url) -> bool {
    if is_front_page(address) {
        return false;
    }
    let host = address.host_str().unwrap_or("");
    let own = name_of(host).map_or("", |(name, ending)| {
        &host[..host.len() - name.len() - ending.len() - 1]
    });
    let spoken: Vec<Vec<Token>> = said.iter().map(|t| tokens(t)).collect();
    let heard = |text: &str| is_spoken(said, &spoken, text);
    let mut usual = 0;
    let mut is_plain = |part: &str| {
        let known = USUAL.contains(&part);
        usual += usize::from(known);
        known || heard(part)
    };
    let mut parts = own
        .split('.')
        .chain(address.path().split(['/', '.']))
        .filter(|p| !p.is_empty());
    let plain = parts.all(&mut is_plain) && usual <= MAX_USUAL;
    let dots = address.path().contains("..") || address.path().contains("//");
    let unheard = address.query_pairs().any(|(k, v)| {
        !(SEARCHED.contains(&k.as_ref()) || heard(&k)) || !(v.is_empty() || heard(&v))
    });
    !plain
        || dots
        || unheard
        || address.port().is_some_and(|p| !heard(&p.to_string()))
        || address.fragment().is_some_and(|f| !f.is_empty())
        || !address.username().is_empty()
        || address.password().is_some()
}

/// Whether `text`, a part of an address, is made of what the person said and of nothing else: no sign that was not said
/// but one between two words, the same everywhere, and no capital in the middle of a word.
fn is_spoken(said: &[String], spoken: &[Vec<Token>], text: &str) -> bool {
    let words = tokens(text);
    let count: usize = spoken.iter().map(Vec::len).sum();
    let signs: Vec<&str> = text
        .split(char::is_alphanumeric)
        .filter(|s| !s.is_empty())
        .collect();
    let even = signs
        .iter()
        .all(|s| *s == signs[0] && s.chars().count() == 1);
    let inside = text.starts_with(char::is_alphanumeric) && text.ends_with(char::is_alphanumeric);
    let odd_case = text.split(|c: char| !c.is_alphanumeric()).any(|w| {
        let after_first = w.chars().skip(1);
        after_first.clone().any(char::is_uppercase)
            && after_first.clone().any(char::is_lowercase)
            && !said.iter().any(|t| t.contains(w))
    });
    !words.is_empty()
        && words.len() <= count
        && !odd_case
        && ((even && inside) || said.iter().any(|t| t.contains(text)))
        && words
            .iter()
            .all(|w| spoken.iter().any(|t| spelled(t, &w.plain).is_some()))
}

/// The longest search that goes to a search page unasked.
const MAX_SEARCH: usize = 100;

/// Whether `address` is the search the local resolver makes of "google ..." and "search youtube for ...": what it
/// holds goes to the search page and to nobody else.
pub(super) fn is_plain_search(address: &Url) -> bool {
    let page = (address.domain(), address.path());
    let key = match page {
        (Some("www.google.com"), "/search") => "q",
        (Some("www.youtube.com"), "/results") => "search_query",
        _ => return false,
    };
    let mut pairs = address.query_pairs();
    let only = pairs.next().filter(|_| pairs.next().is_none());
    address.scheme() == "https"
        && address.fragment().is_none()
        && address.port().is_none()
        && address.username().is_empty()
        && address.password().is_none()
        && only.is_some_and(|(k, v)| k == key && v.chars().count() <= MAX_SEARCH)
}

// ---- programs -----------------------------------------------------------------------------

/// Whether the person named the app called `name`.
pub(super) fn names_program(said: &[String], name: &str) -> bool {
    let name: String = tokens(name).into_iter().map(|t| t.plain).collect();
    let spoken = |t: &String| spelled(&tokens(t), &name).is_some();
    !name.is_empty() && said.iter().any(spoken)
}

/// Whether the person said the path `path`, as it is written or word by word ("slash etc slash hosts").
pub(super) fn holds_path(said: &[String], path: &str) -> bool {
    let path = path.trim().to_lowercase();
    let words: Vec<String> = tokens(&path).into_iter().map(|t| t.plain).collect();
    said.iter().any(|text| {
        let toks: Vec<String> = tokens(text).into_iter().map(|t| t.plain).collect();
        let slashes = toks.iter().filter(|t| *t == "slash").count();
        let spoken: Vec<String> = toks
            .into_iter()
            .filter(|t| !matches!(t.as_str(), "slash" | "dot" | "tilde"))
            .collect();
        text.to_lowercase().contains(&path)
            || (!words.is_empty()
                && slashes >= path.matches('/').count()
                && spoken.windows(words.len()).any(|w| w == words))
    })
}
