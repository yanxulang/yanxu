import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const grammarDir = path.resolve(__dirname, "..");
const corpusPath = path.join(__dirname, "differential_corpus.json");
const corpus = JSON.parse(fs.readFileSync(corpusPath, "utf8"));

const treeSitterBin = path.join(
  grammarDir,
  "node_modules",
  ".bin",
  process.platform === "win32" ? "tree-sitter.cmd" : "tree-sitter",
);

const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "yanxu-ts-diff-"));
let failures = 0;

function parseWithTreeSitter(name, source) {
  const filePath = path.join(tmpDir, `${name}.yx`);
  fs.writeFileSync(filePath, source, "utf8");
  try {
    const stdout = execFileSync(treeSitterBin, ["parse", filePath], {
      cwd: grammarDir,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    const hasError = /\(ERROR\b|\(MISSING\b/.test(stdout);
    return { ok: !hasError, output: stdout };
  } catch (error) {
    return {
      ok: false,
      output: `${error.stdout || ""}${error.stderr || ""}`,
    };
  }
}

try {
  for (const item of corpus.accept) {
    const res = parseWithTreeSitter(`accept_${item.name}`, item.source);
    if (!res.ok) {
      console.error(`FAIL accept/${item.name}: tree-sitter rejected valid Yanxu\n${res.output}`);
      failures += 1;
    }
  }
  for (const item of corpus.reject) {
    const res = parseWithTreeSitter(`reject_${item.name}`, item.source);
    if (res.ok) {
      console.error(`FAIL reject/${item.name}: tree-sitter unexpectedly accepted invalid Yanxu\n${res.output}`);
      failures += 1;
    }
  }
} finally {
  fs.rmSync(tmpDir, { recursive: true, force: true });
}

if (failures > 0) {
  process.exit(1);
}
console.log(
  `tree-sitter differential corpus passed (${corpus.accept.length} accept, ${corpus.reject.length} reject).`,
);
