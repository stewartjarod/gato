"use strict"
// scripts/third-party-licenses.sh builds THIRD_PARTY_LICENSES for the release binary, offline (Ruling H5).
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const os = require("os")
const path = require("path")
const { spawnSync } = require("child_process")

const ROOT = path.join(__dirname, "..")
const SCRIPT = path.join(ROOT, "scripts", "third-party-licenses.sh")
const CARGO = path.join(os.homedir(), ".cargo", "bin", "cargo")
const haveCargo = spawnSync("sh", ["-c", "command -v cargo"]).status === 0 || fs.existsSync(CARGO)
const haveJq = spawnSync("sh", ["-c", "command -v jq"]).status === 0

function run(env) {
  return spawnSync("bash", [SCRIPT, "-"], { cwd: ROOT, encoding: "utf8", env: Object.assign({}, process.env, env), maxBuffer: 64 * 1024 * 1024 })
}

test("the real crate set lists elgato-streamdeck under MPL-2.0 with its license text", { skip: (!haveCargo && "cargo is not installed") || (!haveJq && "jq is not installed") }, (t) => {
  const r = run({ CARGO: haveCargo && spawnSync("sh", ["-c", "command -v cargo"]).status === 0 ? "cargo" : CARGO })
  if (r.status !== 0 && /cargo metadata failed offline/.test(r.stderr)) return t.skip("the cargo registry is not populated (run cargo fetch)")
  assert.equal(r.status, 0, r.stderr)
  assert.match(r.stdout, /^elgato-streamdeck \d+\.\d+\.\d+\nLicense: MPL-2\.0$/m)
  assert.match(r.stdout, /Mozilla Public License/)
  assert.ok(!/^gato-deck /m.test(r.stdout), "the workspace's own crate is not a third-party entry")
})

test("a crate without a license file fails the run, naming the crate; no network is touched", { skip: !haveJq && "jq is not installed" }, () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-deck-test-lic-"))
  try {
    const pkgDir = path.join(dir, "reg", "nolicense-1.0.0")
    fs.mkdirSync(pkgDir, { recursive: true })
    fs.writeFileSync(path.join(pkgDir, "Cargo.toml"), "")
    const withLic = path.join(dir, "reg", "haslicense-2.0.0")
    fs.mkdirSync(withLic, { recursive: true })
    fs.writeFileSync(path.join(withLic, "LICENSE-MIT"), "MIT text here\n")
    const meta = {
      packages: [
        { id: "a", name: "nolicense", version: "1.0.0", license: "MIT", source: "registry+x", manifest_path: path.join(pkgDir, "Cargo.toml"), repository: null },
        { id: "b", name: "haslicense", version: "2.0.0", license: "MIT", source: "registry+x", manifest_path: path.join(withLic, "Cargo.toml"), repository: null },
      ],
      resolve: { nodes: [{ id: "a" }, { id: "b" }] },
    }
    const fake = path.join(dir, "cargo")
    fs.writeFileSync(path.join(dir, "meta.json"), JSON.stringify(meta))
    fs.writeFileSync(fake, `#!/bin/sh\ncase "$*" in *--offline*) cat '${path.join(dir, "meta.json")}' ;; *) echo "cargo called without --offline" >&2; exit 9 ;; esac\n`, { mode: 0o755 })
    const r = run({ CARGO: fake })
    assert.notEqual(r.status, 0)
    assert.match(r.stderr, /nolicense 1\.0\.0 has no license file/)
    // Without the offender the same script succeeds and prints the license text.
    meta.packages.shift(); meta.resolve.nodes.shift()
    fs.writeFileSync(path.join(dir, "meta.json"), JSON.stringify(meta))
    const ok = run({ CARGO: fake })
    assert.equal(ok.status, 0, ok.stderr)
    assert.match(ok.stdout, /^haslicense 2\.0\.0\nLicense: MIT$/m)
    assert.match(ok.stdout, /MIT text here/)
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

function fakeMeta(dir, pkgs) {
  // pkgs: [{name, version, license, files: {fname: text}}]
  const packages = pkgs.map((p, i) => {
    const d = path.join(dir, "reg", `${p.name}-${p.version}`)
    fs.mkdirSync(d, { recursive: true })
    fs.writeFileSync(path.join(d, "Cargo.toml"), "")
    for (const [f, t] of Object.entries(p.files || {})) fs.writeFileSync(path.join(d, f), t)
    return { id: "p" + i, name: p.name, version: p.version, license: p.license, source: "registry+x", manifest_path: path.join(d, "Cargo.toml"), repository: "https://example.test/" + p.name }
  })
  fs.writeFileSync(path.join(dir, "meta.json"), JSON.stringify({ packages, resolve: { nodes: packages.map((p) => ({ id: p.id })) } }))
  const fake = path.join(dir, "cargo")
  fs.writeFileSync(fake, `#!/bin/sh\ncat '${path.join(dir, "meta.json")}'\n`, { mode: 0o755 })
  return fake
}

test("a listed crate version without a license file gets another version's license files, and says so", { skip: !haveJq && "jq is not installed" }, () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-deck-test-lic-"))
  try {
    const fake = fakeMeta(dir, [
      { name: "zune-core", version: "0.4.12", license: "MIT OR Apache-2.0 OR Zlib" },
      { name: "zune-core", version: "0.5.3", license: "MIT OR Apache-2.0 OR Zlib", files: { "LICENSE-MIT": "THE REAL MIT TEXT\n" } },
    ])
    const r = run({ CARGO: fake })
    assert.equal(r.status, 0, r.stderr)
    assert.match(r.stdout, /Same terms as zune-core 0\.5\.3, whose license files follow/)
    assert.equal((r.stdout.match(/THE REAL MIT TEXT/g) || []).length, 2, "printed under both versions")
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("with no sibling version, an MIT-offering listed crate gets the standard MIT text and a note; an unlisted crate still fails", { skip: !haveJq && "jq is not installed" }, () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-deck-test-lic-"))
  try {
    const ok = run({ CARGO: fakeMeta(dir, [{ name: "zune-jpeg", version: "0.4.21", license: "MIT OR Apache-2.0" }]) })
    assert.equal(ok.status, 0, ok.stderr)
    assert.match(ok.stdout, /no license file and no copyright line/)
    assert.match(ok.stdout, /Permission is hereby granted, free of charge/)
    const bad = run({ CARGO: fakeMeta(dir, [{ name: "other", version: "1.0.0", license: "MIT" }]) })
    assert.notEqual(bad.status, 0)
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})
