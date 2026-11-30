"use strict"
// The checks that guard theme compatibility must themselves be proven: a planted violation fails,
// a clean file and an annotated exception pass.
const test = require("node:test")
const assert = require("node:assert/strict")
const path = require("path")
const fs = require("fs")
const os = require("os")
const { spawnSync } = require("child_process")

const T = __dirname
const run = (cmd, args) => spawnSync(cmd, args, { encoding: "utf8" })

test("theme-lint flags every kind of hard-coded style", () => {
  const r = run("bash", [path.join(T, "theme-lint.sh"), path.join(T, "fixtures/theme-bad")])
  assert.equal(r.status, 1)
  for (const what of ["hard-coded hex colour", "Qt.rgba", "named colour", "numeric font size", "hard-coded font family", "numeric corner radius"])
    assert.ok(r.stdout.includes(what), "reports " + what + "\n" + r.stdout)
})

test("theme-lint passes token use, comments, transparent and theme-ok lines", () => {
  const r = run("bash", [path.join(T, "theme-lint.sh"), path.join(T, "fixtures/theme-good")])
  assert.equal(r.status, 0, r.stdout)
})

test("theme-lint skips .worktrees and .superpowers but still scans the rest of the tree", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "theme-lint-scope-"))
  try {
    const bad = 'import QtQuick\nRectangle { color: "#ff0000" }\n'
    const plant = (rel) => { fs.mkdirSync(path.dirname(path.join(root, rel)), { recursive: true }); fs.writeFileSync(path.join(root, rel), bad) }
    plant(".worktrees/x/a.qml")
    plant(".superpowers/y/b.qml")
    fs.writeFileSync(path.join(root, "ok.qml"), "import QtQuick\nRectangle {}\n")
    const skipped = run("bash", [path.join(T, "theme-lint.sh"), root])
    assert.equal(skipped.status, 0, skipped.stdout)
    plant("sub/a.qml")
    const seen = run("bash", [path.join(T, "theme-lint.sh"), root])
    assert.equal(seen.status, 1, seen.stdout)
    assert.match(seen.stdout, /sub\/a\.qml/)
    assert.doesNotMatch(seen.stdout, /\.worktrees|\.superpowers/)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test("tokens.js reports tokens the shell does not provide, and only those", () => {
  const r = run("node", [path.join(T, "tokens.js"), "--commons", path.join(T, "fixtures/commons"), "--root", path.join(T, "fixtures/tokens-bad")])
  assert.equal(r.status, 1)
  assert.match(r.stdout, /Color\.popups\.notAThing/)
  assert.match(r.stdout, /Style\.noSuchStyle/)
  assert.doesNotMatch(r.stdout, /Color\.foreground|Color\.popups\.text|Style\.space/)
})

test("tokens.js exits 2 (skipped) when Commons is missing", () => {
  const r = run("node", [path.join(T, "tokens.js"), "--commons", "/nonexistent/Commons"])
  assert.equal(r.status, 2)
})

// ---------------------------------------------------------------------------------------------------------
// B1: every Text (and Label) must say `textFormat: Text.PlainText`. The Qt default is AutoText, which renders
// HTML found in a string, and several strings come from the LAN or the web (light names, window titles, ...).
// Exemption: `// rich-ok: <why>` on the same or the preceding line, for fixed strings only.

// Returns [{line, type}] for every Text-like block in `src` that lacks a direct `textFormat: Text.PlainText`.
function textWithoutPlainText(src) {
  const bad = []
  const n = src.length
  const lineOf = (i) => src.slice(0, i).split("\n").length
  // blank out comments and strings (keeping offsets and newlines) so braces inside them don't count
  let clean = ""
  for (let i = 0; i < n; ) {
    const c = src[i], d = src[i + 1]
    if (c === "/" && d === "/") { while (i < n && src[i] !== "\n") { clean += " "; i++ } }
    else if (c === "/" && d === "*") { while (i < n && !(src[i] === "*" && src[i + 1] === "/")) { clean += src[i] === "\n" ? "\n" : " "; i++ } clean += "  "; i += 2 }
    else if (c === '"' || c === "'") {
      const q = c; clean += q; i++
      while (i < n && src[i] !== q && src[i] !== "\n") { if (src[i] === "\\") { clean += "  "; i += 2 } else { clean += " "; i++ } }
      clean += q; i++
    } else { clean += c; i++ }
  }
  const lines = src.split("\n")
  const re = /(^|[^A-Za-z0-9_.])(Text|Label)\s*\{/g
  let m
  while ((m = re.exec(clean))) {
    const open = m.index + m[0].length - 1
    let depth = 0, j = open, hasFormat = false
    for (; j < n; j++) {
      if (clean[j] === "{") depth++
      else if (clean[j] === "}") { depth--; if (depth === 0) break }
      else if (depth === 1 && clean.startsWith("textFormat", j) && /^textFormat\s*:\s*Text\.PlainText\b/.test(clean.slice(j))) hasFormat = true
    }
    const ln = lineOf(open)
    const ok = /\/\/\s*rich-ok:\s*\S/.test(lines[ln - 1] || "") || /\/\/\s*rich-ok:\s*\S/.test(lines[ln - 2] || "")
    if (!hasFormat && !ok) bad.push({ line: ln, type: m[2] })
  }
  return bad
}

function qmlFiles(dir, out = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if ([".git", ".worktrees", ".superpowers", ".omarchy-ref", "tests", "node_modules", "target"].includes(e.name)) continue
    const p = path.join(dir, e.name)
    if (e.isDirectory()) qmlFiles(p, out)
    else if (e.name.endsWith(".qml")) out.push(p)
  }
  return out
}

test("text lint: flags Text/Label without PlainText, accepts PlainText and rich-ok", () => {
  const bad = textWithoutPlainText('Item {\n  Text { text: "a" }\n  Text{ text: "b" }\n  Label {\n    text: "{x}"\n  }\n  Text {\n    textFormat: Text.RichText\n  }\n}\n')
  assert.deepEqual(bad.map((b) => b.line), [2, 3, 4, 7])
  assert.equal(bad[2].type, "Label")
  const good = textWithoutPlainText('Item {\n  Text { textFormat: Text.PlainText; text: "a" }\n  // rich-ok: fixed markup\n  Text { text: "<b>x</b>" }\n  Text { text: "y" } // rich-ok: fixed\n  Rectangle { Text.Foo: 1 }\n}\n')
  assert.deepEqual(good, [])
})

test("every Text in the plugin sets textFormat: Text.PlainText", () => {
  const root = path.join(T, "..")
  const offenders = []
  for (const f of qmlFiles(root))
    for (const b of textWithoutPlainText(fs.readFileSync(f, "utf8"))) offenders.push(path.relative(root, f) + ":" + b.line + " " + b.type)
  assert.deepEqual(offenders, [], "add `textFormat: Text.PlainText`:\n" + offenders.join("\n"))
})
