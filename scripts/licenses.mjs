// The work behind licenses.sh: reads the output of `cargo metadata` from stdin and writes THIRD-PARTY-LICENSES.txt.
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

const OUT = "THIRD-PARTY-LICENSES.txt";
const die = (why) => {
  console.error(`Error: ${why}`);
  process.exit(1);
};

// ---- the parts of the app that are in no package list

const GITHUB = "https://raw.githubusercontent.com";
/** [name, version, licence, who, files: [address, SHA-256]]. Versions: cmake/*.cmake of sherpa-onnx and of its parts. */
const OTHERS = [
  ["Silero VAD", "5", "MIT", "", [[`${GITHUB}/snakers4/silero-vad/v5.1.2/LICENSE`, "2e63e9a38b6e8fc0c7bc37ce174caca1862870856c6daf5697cfb785e925520b"]]],
  ["sherpa-onnx", "1.13.8", "Apache-2.0", "Copyright (c) Xiaomi Corporation and the sherpa-onnx authors", [[`${GITHUB}/k2-fsa/sherpa-onnx/v1.13.8/LICENSE`, "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"]]],
  ["kaldi-native-fbank", "1.22.3", "Apache-2.0", "Copyright (c) Xiaomi Corporation", [[`${GITHUB}/csukuangfj/kaldi-native-fbank/v1.22.3/LICENSE`, "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"]]],
  ["kaldi-decoder", "0.3.0", "Apache-2.0", "Copyright (c) Xiaomi Corporation", [[`${GITHUB}/k2-fsa/kaldi-decoder/v0.3.0/LICENSE`, "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"]]],
  ["kaldifst", "1.8.0", "Apache-2.0", "", [[`${GITHUB}/k2-fsa/kaldifst/v1.8.0/LICENSE`, "a682d6efd1ee5dee08a8e405c233c2c198ea70ae0718129daa83ab58cfe31c5d"]]],
  [
    "OpenFst",
    "1.8.5",
    "Apache-2.0",
    "Copyright Google LLC",
    [
      [`${GITHUB}/csukuangfj/openfst/v1.8.5-2026-04-10/COPYING`, "4300529197035fd3452350718a0b8cee984e9412c9932d7f35fcde849fc97a4b"],
      [`${GITHUB}/k2-fsa/sherpa-onnx/v1.13.8/LICENSE`, "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"],
    ],
  ],
  ["simple-sentencepiece", "0.7", "Apache-2.0", "", [[`${GITHUB}/pkufool/simple-sentencepiece/v0.7/LICENSE`, "c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4"]]],
  [
    "KISS FFT",
    "febd4ca",
    "BSD-3-Clause",
    "Copyright (c) 2003-2010 Mark Borgerding",
    [
      [`${GITHUB}/mborgerding/kissfft/febd4caeed32e33ad8b2e0bb5ea77542c40f18ec/COPYING`, "a2840585f8411be8e6826a31ef15ae65c950bd74a2437a73b013398a934ad0c6"],
      [`${GITHUB}/mborgerding/kissfft/febd4caeed32e33ad8b2e0bb5ea77542c40f18ec/LICENSES/BSD-3-Clause`, "4d6bcab46f27d6d0c878e8305d4bdcfe040d52bf6656b9771f04c9fb9902c0ed"],
    ],
  ],
  ["hclust-cpp", "2026-02-25", "BSD-2-Clause", "", [[`${GITHUB}/csukuangfj/hclust-cpp/2026-02-25/LICENSE`, "e361d842da1d290351860ad6dcce2673a1e42e4f873a3ae1ff4eb92c6adaa882"]]],
  ["JSON for Modern C++", "3.12.0", "MIT", "", [[`${GITHUB}/nlohmann/json/v3.12.0/LICENSE.MIT`, "46a65cffd1ea955132d95a8dd921640714a8d6b537d2e4e482d31145ae95b603"]]],
  ["Eigen", "5.0.1", "MPL-2.0", "Its source: https://gitlab.com/libeigen/eigen/-/tree/5.0.1", [["https://gitlab.com/libeigen/eigen/-/raw/5.0.1/COPYING.MPL2", "66a3107d5ad6a058aab753eaac2047ccb2ed0e39465dd0fe5844da3e300d5172"]]],
  [
    "ONNX Runtime",
    "1.28.2",
    "MIT",
    "The second text is about the work of others in it",
    [
      [`${GITHUB}/microsoft/onnxruntime/v1.28.2/LICENSE`, "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c"],
      [`${GITHUB}/microsoft/onnxruntime/v1.28.2/ThirdPartyNotices.txt`, "0e07b95f3a8d6230037707c5c4a2b554d12c4cb67369669ac255635528ffcee2"],
    ],
  ],
];

// ---- the packages

/** What the app is linked with: not what only builds or tests it, and not the macros, which run while it is built. */
function crates(metadata) {
  const packages = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const app = metadata.packages.find((p) => p.name === "atlas" && p.source === null) ?? die("there is no package atlas.");
  const seen = new Set();
  const visit = (id) => {
    const isMacro = packages.get(id).targets.some((t) => t.kind.includes("proc-macro"));
    if (seen.has(id) || isMacro) return;
    seen.add(id);
    for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k) => k.kind === null)) visit(d.pkg);
  };
  visit(app.id);
  return [...seen]
    .map((id) => packages.get(id))
    .filter((p) => p.source !== null)
    .map((p) => ({ name: p.name, version: p.version, license: p.license ?? "see below", authors: p.authors, dir: dirname(p.manifest_path) }));
}

/** What the windows are made with, and what that needs. */
function scripts() {
  const found = new Map();
  const visit = (name, from) => {
    let at = from;
    while (!existsSync(join(at, "node_modules", name))) {
      if (at === dirname(at)) die(`the package ${name} is not installed. Run ./scripts/setup.sh first.`);
      at = dirname(at);
    }
    const dir = realpathSync(join(at, "node_modules", name));
    if (found.has(dir)) return;
    const p = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
    const author = typeof p.author === "string" ? p.author : p.author?.name;
    found.set(dir, { name, version: p.version, license: p.license, authors: author ? [author] : [], dir });
    for (const d of Object.keys(p.dependencies ?? {})) visit(d, dir);
  };
  for (const name of Object.keys(JSON.parse(readFileSync("package.json", "utf8")).dependencies)) visit(name, process.cwd());
  return [...found.values()];
}

// ---- their texts

const MIT = `Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;

const tidy = (text) => text.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n").replace(/[ \t]+$/gm, "").replace(/^\n+|\s+$/g, "");
const isMit = (text) => text.replace(/\s+/g, " ").includes("Permission is hereby granted, free of charge, to any person obtaining a copy");

/** Packages without a licence file, and another one of the same authors under the same licence that has it. */
const SAME_AS = { "alloc-stdlib": "alloc-no-stdlib", selectors: "cssparser" };

function texts(p, all) {
  const named = /^(licen[cs]e|copying|copyright|notice|unlicense)/i;
  const files = readdirSync(p.dir)
    .filter((f) => named.test(f) && statSync(join(p.dir, f)).isFile())
    .sort()
    .map((f) => ({ file: f, text: tidy(readFileSync(join(p.dir, f), "utf8")) }));
  const choices = p.license.split(/ OR |\//).map((s) => s.trim());
  const mayBeMit = choices.includes("MIT") && !/ AND /.test(p.license);
  const mit = files.filter((t) => isMit(t.text));
  // Where there is a choice it is MIT: its text is the shortest. What a notice says has to be passed on either way.
  if (mayBeMit && mit.length > 0) return [...mit, ...files.filter((t) => /^(notice|copyright)/i.test(t.file) && !mit.includes(t))].map((t) => t.text);
  if (files.length > 0) return files.map((t) => t.text);
  const who = p.authors.map((a) => a.replace(/\s*<[^>]*>/, "")).join(", ") || `the authors of ${p.name}`;
  if (mayBeMit) return [`Copyright (c) ${who}\n\n${MIT}`];
  const other = all.find((o) => o.name === SAME_AS[p.name] && o.license === p.license);
  if (other) return texts(other, all);
  return die(`${p.name} ${p.version} (${p.license}) has no licence text. Add a case for it to scripts/licenses.mjs.`);
}

async function fetched([address, sha256]) {
  const reply = await fetch(address);
  if (!reply.ok) die(`${address} cannot be read (${reply.status}).`);
  const bytes = Buffer.from(await reply.arrayBuffer());
  if (createHash("sha256").update(bytes).digest("hex") !== sha256) die(`${address} is not what was expected.`);
  return tidy(bytes.toString("utf8"));
}

// ---- the file

const line = (p) => `${p.name} ${p.version} (${p.license})`;
const byName = (a, b) => (line(a).toLowerCase() < line(b).toLowerCase() ? -1 : 1);

const input = readFileSync(0, "utf8");
const metadata = input ? JSON.parse(input) : die("cargo metadata gave no answer.");
const parts = OTHERS.map(([name, version, license, who, files]) => ({ name, version, license, who, files }));
const toolchain = /channel = "(.*)"/.exec(readFileSync("rust-toolchain.toml", "utf8"))[1];
const std = { name: "The standard library of Rust", version: toolchain, license: "MIT OR Apache-2.0", own: [`Copyright (c) The Rust Project Contributors\n\n${MIT}`] };
const groups = [
  ["Parts that are built into the app", [...parts, std]],
  ["Rust packages", crates(metadata).sort(byName)],
  ["JavaScript packages", scripts().sort(byName)],
];

const RULE = "=".repeat(100);
const list = groups.map(([title, all]) => `${title}\n\n${all.map((p) => `  ${line(p)}`).join("\n")}\n`).join("\n");
const head = `The work of others in Atlas, and the terms it is used under.\nWritten by scripts/licenses.sh.\n\n${list}`;

if (process.argv[2] === "--check") {
  const there = existsSync(OUT) ? readFileSync(OUT, "utf8") : "";
  if (!there.startsWith(head)) die(`${OUT} does not name the packages of this version. Run ./scripts/licenses.sh and commit it.`);
  console.log(`${OUT} names all packages.`);
} else {
  // Many packages have the very same text: it is there once, under all their names.
  const users = new Map();
  const all = groups.flatMap(([, some]) => some);
  for (const p of all) {
    const own = p.own ?? (p.files ? await Promise.all(p.files.map(fetched)) : texts(p, all));
    for (const text of own) users.set(text, [...(users.get(text) ?? []), p.who ? `${line(p)}. ${p.who}` : line(p)]);
  }
  const body = [...users].map(([text, names]) => `${RULE}\n${names.join("\n")}\n${RULE}\n\n${text}\n`).join("\n");
  const whole = `${head}\n${body}`;
  if (whole.includes(homedir())) die("a text names your home folder; nothing was written.");
  writeFileSync(OUT, whole);
  console.log(`${OUT}: ${groups.map(([title, all]) => `${all.length} ${title}`).join(", ")}, ${users.size} texts.`);
}
