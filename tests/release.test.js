"use strict"
// Version hygiene: one valid SemVer in manifest.json that matches the changelog, and the
// Conventional Commits hook (.githooks/commit-msg) accepts and rejects the right first lines.
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const os = require("os")
const path = require("path")
const { spawnSync } = require("child_process")

const ROOT = path.join(__dirname, "..")
const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$/
const man = () => JSON.parse(fs.readFileSync(path.join(ROOT, "manifest.json"), "utf8"))
const log = () => fs.readFileSync(path.join(ROOT, "CHANGELOG.md"), "utf8")
const key = (v) => v.split(/[-+]/)[0].split(".").map(Number)

test("manifest.json has a valid SemVer version and a namespaced id", () => {
  assert.match(man().version, SEMVER)
  assert.match(man().id, /^[a-z0-9]+(\.[a-z0-9-]+)+$/, "id is <owner>.<name>")
})

test("manifest kinds and entry points agree, and the files exist", () => {
  const m = man()
  const want = { "bar-widget": ["barWidget", "barWidget"], service: ["service", null], overlay: ["overlay", null], panel: ["panel", null] }
  for (const k of m.kinds) {
    assert.ok(want[k], "known kind " + k)
    const file = m.entryPoints[want[k][0]]
    assert.ok(file, "entry point for " + k)
    assert.ok(fs.existsSync(path.join(ROOT, file)), file + " exists")
    if (want[k][1]) assert.ok(m[want[k][1]], k + " block present")
  }
})

test("OMARCHY_MIN_VERSION is a version", () => {
  assert.match(fs.readFileSync(path.join(ROOT, "OMARCHY_MIN_VERSION"), "utf8").trim(), /^\d+\.\d+\.\d+$/)
})

// Versions released before the public repository sit under this heading as `### x.y.z - date`, with no
// brackets: they have no tags or compare links there.
const BEFORE = "\n## Before the public repository\n"

test("CHANGELOG.md starts with Unreleased and its newest release is the manifest version", () => {
  const [current, before = ""] = log().split(BEFORE)
  const heads = [...current.matchAll(/^## \[([^\]]+)\](?: - (\d{4}-\d{2}-\d{2}))?$/gm)]
  assert.ok(heads.length >= 1, "an Unreleased section")
  assert.equal(heads[0][1], "Unreleased", "Unreleased comes first")
  const older = [...before.matchAll(/^### (\S+) - (\d{4}-\d{2}-\d{2})$/gm)]
  assert.doesNotMatch(before, /^## \[/m, "nothing bracketed below the old-versions heading")
  const released = heads.filter((h) => h[1] !== "Unreleased").concat(older)
  if (released.length === 0) {
    assert.equal(man().version, "0.0.0", "only 0.0.0 may have no released section")
    return
  }
  assert.equal(released[0][1], man().version)
  for (const h of released) {
    assert.match(h[1], SEMVER)
    assert.ok(h[2], "release " + h[1] + " has a date")
    // The public repo starts without the old repo's tags, so entries carry no compare links; release.sh adds them.
  }
  for (let i = 1; i < released.length; i++) {
    const a = key(released[i - 1][1]), b = key(released[i][1])
    assert.ok(a[0] > b[0] || (a[0] === b[0] && (a[1] > b[1] || (a[1] === b[1] && a[2] > b[2]))), "versions descend")
  }
})

function hook(line) {
  const f = path.join(fs.mkdtempSync(path.join(os.tmpdir(), "cm-")), "MSG")
  fs.writeFileSync(f, line + "\n\nbody\n")
  const r = spawnSync("sh", [path.join(ROOT, ".githooks", "commit-msg"), f], { encoding: "utf8" })
  fs.rmSync(path.dirname(f), { recursive: true, force: true })
  return r
}

test("commit-msg hook accepts Conventional Commits", () => {
  for (const ok of [
    "feat: add a thing",
    "fix(setup): find the book after the first download",
    "feat(sync)!: rename the position setting",
    "chore(release): 0.2.0",
    "docs: add a changelog",
    "Merge branch 'x'",
    'Revert "feat: x"'
  ]) assert.equal(hook(ok).status, 0, ok)
})

test("commit-msg hook rejects everything else", () => {
  for (const bad of [
    "Added a thing",
    "feat add a thing",
    "feat:no space",
    "Feat: capitalised type",
    "feature: wrong type",
    "fix(): empty scope",
    "wip",
    "feat: " + "x".repeat(100)
  ]) assert.notEqual(hook(bad).status, 0, bad)
})

// ------------------------------------------------------------------ the daemon crate and the release flow

const crypto = require("crypto")
const madeDirs = []
process.on("exit", () => madeDirs.forEach((d) => fs.rmSync(d, { recursive: true, force: true })))
const GIT_ENV = { ...process.env, GIT_AUTHOR_NAME: "ci", GIT_AUTHOR_EMAIL: "ci@example.com", GIT_COMMITTER_NAME: "ci", GIT_COMMITTER_EMAIL: "ci@example.com" }
const git = (dir, ...a) => {
  const r = spawnSync("git", a, { cwd: dir, env: GIT_ENV, encoding: "utf8" })
  assert.equal(r.status, 0, `git ${a.join(" ")}: ${r.stderr}`)
  return r.stdout.trim()
}
const put = (dir, rel, text) => {
  fs.mkdirSync(path.dirname(path.join(dir, rel)), { recursive: true })
  fs.writeFileSync(path.join(dir, rel), text)
}

test("deck/Cargo.toml and Cargo.lock agree on gato-deck's version, and match the manifest once released", () => {
  const toml = fs.readFileSync(path.join(ROOT, "deck", "Cargo.toml"), "utf8")
  const crate = toml.match(/^version = "([^"]+)"/m)[1]
  const lock = fs.readFileSync(path.join(ROOT, "deck", "Cargo.lock"), "utf8")
  const locked = lock.match(/^name = "gato-deck"\nversion = "([^"]+)"/m)[1]
  assert.equal(locked, crate, "Cargo.lock's gato-deck entry")
  if (man().version !== "0.0.0") assert.equal(crate, man().version, "release.sh bumps both together")
})

test("deck/gato-deck.pin, when present, holds a tag, a source hash and an x86_64 sha256", () => {
  const pin = path.join(ROOT, "deck", "gato-deck.pin")
  if (!fs.existsSync(pin)) return
  const text = fs.readFileSync(pin, "utf8")
  assert.match(text, /^tag=v\d+\.\d+\.\d+/m)
  assert.match(text, /^source=[0-9a-f]{64}$/m)
  assert.match(text, /^x86_64=[0-9a-f]{64}$/m)
})

test("ci.yml builds the daemon on tags and attaches the binary and its sha256 to the release", () => {
  const ci = fs.readFileSync(path.join(ROOT, ".github", "workflows", "ci.yml"), "utf8")
  assert.match(ci, /^  deck:$/m, "a deck job")
  assert.match(ci, /cargo build --release --locked/)
  assert.match(ci, /needs: \[commits, test, deck\]/, "the release waits for the binary")
  assert.match(ci, /gh release create .*gato-deck-x86_64 gato-deck-x86_64\.sha256/s)
})

// A throwaway repo with the release script and setup.sh copied in, and a deck crate at 0.0.0 (not yet
// released) in Cargo.toml/Cargo.lock, so release.sh can run for real without touching this checkout.
function releaseRepo() {
  const d = fs.mkdtempSync(path.join(os.tmpdir(), "release-repo-"))
  madeDirs.push(d)
  git(d, "init", "-q", "-b", "main")
  put(d, "manifest.json", JSON.stringify({ schemaVersion: 1, id: "stewartjarod.gato", name: "x", version: "0.0.0", author: "x", description: "x", kinds: ["service"], entryPoints: { service: "Service.qml" } }, null, 2) + "\n")
  put(d, "CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n[Unreleased]: https://github.com/example/omagato\n")
  put(d, "deck/Cargo.toml", '[package]\nname = "gato-deck"\nversion = "0.0.0"\nedition = "2021"\n\n[dependencies]\nserde = "1"\n')
  put(d, "deck/Cargo.lock", 'version = 4\n\n[[package]]\nname = "gato-deck"\nversion = "0.0.0"\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\n')
  put(d, "deck/src/main.rs", "fn main() {}\n")
  put(d, "scripts/release.sh", fs.readFileSync(path.join(ROOT, "scripts", "release.sh")))
  put(d, "setup.sh", fs.readFileSync(path.join(ROOT, "setup.sh")))
  git(d, "add", "-A")
  git(d, "commit", "-q", "-m", "feat: start")
  return d
}
const runIn = (dir, args, extra = {}) => spawnSync("bash", args, { cwd: dir, env: { ...GIT_ENV, ...extra }, encoding: "utf8" })

test("release.sh bumps the manifest and the daemon crate together, then commits and tags", () => {
  const d = releaseRepo()
  const r = runIn(d, [path.join(d, "scripts", "release.sh")])
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.equal(JSON.parse(fs.readFileSync(path.join(d, "manifest.json"), "utf8")).version, "0.1.0")
  const toml = fs.readFileSync(path.join(d, "deck", "Cargo.toml"), "utf8")
  assert.match(toml, /^version = "0\.1\.0"$/m)
  assert.match(toml, /^serde = "1"$/m, "dependencies untouched")
  const lock = fs.readFileSync(path.join(d, "deck", "Cargo.lock"), "utf8")
  assert.match(lock, /name = "gato-deck"\nversion = "0\.1\.0"/)
  assert.match(lock, /name = "serde"\nversion = "1\.0\.0"/, "other packages untouched")
  assert.equal(git(d, "tag", "-l", "v0.1.0"), "v0.1.0")
  assert.equal(git(d, "log", "-1", "--format=%s"), "chore(release): 0.1.0")
  const files = git(d, "show", "--name-only", "--format=", "HEAD").split("\n")
  assert.ok(files.includes("deck/Cargo.toml") && files.includes("deck/Cargo.lock"), files.join(","))
})

test("release.sh keeps the old-versions section below the new release and out of its notes", () => {
  const d = releaseRepo()
  put(d, "manifest.json", fs.readFileSync(path.join(d, "manifest.json"), "utf8").replace('"0.0.0"', '"0.2.1"'))
  put(d, "deck/Cargo.toml", fs.readFileSync(path.join(d, "deck", "Cargo.toml"), "utf8").replace('"0.0.0"', '"0.2.1"'))
  put(d, "deck/Cargo.lock", fs.readFileSync(path.join(d, "deck", "Cargo.lock"), "utf8").replace('version = "0.0.0"', 'version = "0.2.1"'))
  put(d, "CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n### Added\n- **cli:** new thing\n\n## Before the public repository\n\nOld.\n\n### 0.2.1 - 2026-10-30\n\n#### Changed\n- old thing\n\n[Unreleased]: https://github.com/example/omagato\n")
  git(d, "commit", "-qam", "chore: old versions")
  const r = runIn(d, [path.join(d, "scripts", "release.sh")])
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.ok(r.stdout.includes("new thing") && !r.stdout.includes("old thing"), "the notes are Unreleased only: " + r.stdout)
  const text = fs.readFileSync(path.join(d, "CHANGELOG.md"), "utf8")
  const at = (s) => text.indexOf(s)
  assert.ok(at("## [Unreleased]") < at("## [0.3.0] - ") && at("## [0.3.0] - ") < at("- **cli:** new thing"), text)
  assert.ok(at("- **cli:** new thing") < at("## Before the public repository"), text)
  assert.ok(at("## Before the public repository") < at("### 0.2.1 - 2026-10-30") && at("- old thing") > 0, text)
  assert.equal(text.split("- old thing").length, 2, "the old entry appears once")
  assert.match(text, /^\[Unreleased\]: https:\/\/github\.com\/example\/omagato\/compare\/v0\.3\.0\.\.\.HEAD$/m)
  assert.match(text, /^\[0\.3\.0\]: https:\/\/github\.com\/example\/omagato\/releases\/tag\/v0\.3\.0$/m)
})

// A stand-in for `gh release download`: writes the asset and its .sha256 into --dir.
function fakeGh() {
  const bin = fs.mkdtempSync(path.join(os.tmpdir(), "fake-gh-"))
  madeDirs.push(bin)
  const gh = path.join(bin, "gh")
  fs.writeFileSync(gh, `#!/bin/sh
if [ "$1 $2" = "release view" ]; then printf 'gato-deck-x86_64\\ngato-deck-x86_64.sha256\\n'; [ -n "$FAKE_NO_LICENSES" ] || echo THIRD_PARTY_LICENSES; exit 0; fi
dir=""; while [ $# -gt 0 ]; do case $1 in --dir|-D) dir=$2; shift ;; esac; shift; done
mkdir -p "$dir"; printf '%s' "$FAKE_ASSET" > "$dir/gato-deck-x86_64"
if [ -n "$FAKE_BAD" ]; then echo "0000000000000000000000000000000000000000000000000000000000000000  gato-deck-x86_64" > "$dir/gato-deck-x86_64.sha256"
else (cd "$dir" && sha256sum gato-deck-x86_64 > gato-deck-x86_64.sha256); fi
`, { mode: 0o755 })
  return bin
}
const ghEnv = (bin, extra = {}) => ({ PATH: `${bin}:${process.env.PATH}`, FAKE_ASSET: "fake-binary", ...extra })

test("release.sh --pin writes the pin for a published tag, from the tag's own sources, and commits it", () => {
  const d = releaseRepo()
  assert.equal(runIn(d, [path.join(d, "scripts", "release.sh")]).status, 0)
  const bin = fakeGh()
  const r = runIn(d, [path.join(d, "scripts", "release.sh"), "--pin", "v0.1.0"], ghEnv(bin))
  assert.equal(r.status, 0, r.stdout + r.stderr)
  const pin = fs.readFileSync(path.join(d, "deck", "gato-deck.pin"), "utf8")
  const source = spawnSync("bash", [path.join(d, "setup.sh"), "--source-hash"], { encoding: "utf8" }).stdout.trim()
  assert.match(pin, /^tag=v0\.1\.0$/m)
  assert.match(pin, new RegExp(`^source=${source}$`, "m"), "the same source hash setup.sh computes")
  assert.match(pin, new RegExp(`^x86_64=${crypto.createHash("sha256").update("fake-binary").digest("hex")}$`, "m"))
  assert.equal(git(d, "log", "-1", "--format=%s"), "chore(release): pin gato-deck 0.1.0")
  assert.equal(git(d, "tag", "-l", "v0.1.0"), "v0.1.0", "the tag is untouched")
})

test("release.sh --pin refuses a release that has no THIRD_PARTY_LICENSES asset", () => {
  const d = releaseRepo()
  assert.equal(runIn(d, [path.join(d, "scripts", "release.sh")]).status, 0)
  const r = runIn(d, [path.join(d, "scripts", "release.sh"), "--pin", "v0.1.0"], ghEnv(fakeGh(), { FAKE_NO_LICENSES: "1" }))
  assert.notEqual(r.status, 0)
  assert.match(r.stderr, /THIRD_PARTY_LICENSES/)
  assert.equal(fs.existsSync(path.join(d, "deck", "gato-deck.pin")), false)
})

test("release.sh --pin refuses a binary that does not match its .sha256", () => {
  const d = releaseRepo()
  assert.equal(runIn(d, [path.join(d, "scripts", "release.sh")]).status, 0)
  const r = runIn(d, [path.join(d, "scripts", "release.sh"), "--pin", "v0.1.0"], ghEnv(fakeGh(), { FAKE_BAD: "1" }))
  assert.notEqual(r.status, 0)
  assert.ok(r.stderr.includes("does not match its .sha256"), r.stderr)
  assert.equal(fs.existsSync(path.join(d, "deck", "gato-deck.pin")), false)
})

test("release.sh --pin refuses when the deck sources changed after the tag", () => {
  const d = releaseRepo()
  assert.equal(runIn(d, [path.join(d, "scripts", "release.sh")]).status, 0)
  put(d, "deck/src/main.rs", "fn main() { println!(\"changed\"); }\n")
  git(d, "commit", "-qam", "fix(deck): change after the tag")
  const r = runIn(d, [path.join(d, "scripts", "release.sh"), "--pin", "v0.1.0"], ghEnv(fakeGh()))
  assert.notEqual(r.status, 0)
  assert.ok(r.stderr.includes("deck sources changed after v0.1.0"), r.stderr)
  assert.equal(fs.existsSync(path.join(d, "deck", "gato-deck.pin")), false)
})
