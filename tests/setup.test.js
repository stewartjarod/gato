"use strict"
// setup.sh and menu-entry.sh, run for real but in a sandbox: HOME, TMPDIR and the cache live in a temp
// dir, and PATH starts with stubs for pkexec, systemctl, udevadm, curl and cargo that only log their
// arguments. Nothing here touches systemd, /etc, the network or the real menu file.
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const os = require("os")
const path = require("path")
const crypto = require("crypto")
const { spawnSync } = require("child_process")

const ROOT = path.join(__dirname, "..")
const FIXTURE = path.join(ROOT, "tests", "fixtures", "menu", "omarchy-menu.before.jsonc")
const RULE_DST = "/etc/udev/rules.d/70-omagato.rules"

function which(cmd) {
  const r = spawnSync("sh", ["-c", `command -v ${cmd}`], { encoding: "utf8" })
  return r.status === 0 ? r.stdout.trim() : ""
}
const PY = which("python3")
const PY_DIR = PY ? path.dirname(PY) : "/usr/bin"
const ARCH = spawnSync("uname", ["-m"], { encoding: "utf8" }).stdout.trim()
const sha256 = (buf) => crypto.createHash("sha256").update(buf).digest("hex")

const made = []
process.on("exit", () => made.forEach((d) => fs.rmSync(d, { recursive: true, force: true })))

function sandbox() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "setup-test-"))
  made.push(dir)
  const s = { dir, home: path.join(dir, "home"), bin: path.join(dir, "bin"), log: path.join(dir, "calls.log"), menu: path.join(dir, "menu.jsonc") }
  fs.mkdirSync(s.home)
  fs.mkdirSync(s.bin)
  s.run = path.join(dir, "run")
  fs.mkdirSync(s.run, { mode: 0o700 })
  // Every stub records its name and arguments in the log; that is how the tests see what would have run.
  const logger = (name) => `printf '%s %s\\n' ${name} "$*" >> '${s.log}'`
  // pkexec logs its argv; for `install -Dm644 -- <src> <dst>` it also keeps a copy of <src>, which is the
  // file root would have installed.
  stub(s, "pkexec", `${logger("pkexec")}
[ "$1" = /usr/bin/install ] && cp "$4" '${path.join(dir, "installed.rules")}'
exit 0`)
  stub(s, "systemctl", logger("systemctl"))
  stub(s, "udevadm", logger("udevadm"))
  // curl copies the file named in $SERVE into the -o target, so each test chooses the payload.
  stub(s, "curl", `args="$*"; out=""; while [ $# -gt 0 ]; do [ "$1" = -o ] && out=$2; shift; done
cp '${path.join(dir, "serve")}' "$out"
printf 'curl %s\\n' "$args" >> '${s.log}'`)
  return s
}

function stub(s, name, body) {
  fs.writeFileSync(path.join(s.bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 })
}

function env(s, extra = {}) {
  return {
    PATH: `${s.bin}:${PY_DIR}:/usr/bin:/bin`,
    HOME: s.home,
    TMPDIR: s.dir,
    XDG_CONFIG_HOME: "",
    XDG_CACHE_HOME: path.join(s.dir, "cache"),
    OMARCHY_MENU_EXTENSIONS: s.menu,
    XDG_RUNTIME_DIR: s.run,
    // setup.sh honors these two only with GATO_SETUP_TEST=1 (see its header).
    GATO_SETUP_TEST: "1",
    GATO_SETUP_PKEXEC: path.join(s.bin, "pkexec"),
    GATO_SETUP_RULES_DST: path.join(s.dir, "etc-rules", "70-omagato.rules"),
    ...extra,
  }
}

// `script` is a file name under the repo, or an absolute path (the copied mini root).
function run(script, args, s, opts = {}) {
  const file = path.isAbsolute(script) ? script : path.join(ROOT, script)
  return spawnSync("bash", [file, ...args], {
    env: env(s, opts.env), input: opts.input ?? "", encoding: "utf8", cwd: s.dir,
  })
}

const calls = (s) => (fs.existsSync(s.log) ? fs.readFileSync(s.log, "utf8") : "")

// A copy of the parts setup.sh reads, so the daemon step can be exercised with a pin of our choosing.
function miniRoot(s) {
  const root = path.join(s.dir, "root")
  fs.mkdirSync(path.join(root, "deck"), { recursive: true })
  fs.mkdirSync(path.join(root, "packaging"))
  fs.copyFileSync(path.join(ROOT, "setup.sh"), path.join(root, "setup.sh"))
  fs.copyFileSync(path.join(ROOT, "menu-entry.sh"), path.join(root, "menu-entry.sh"))
  for (const f of ["packaging/70-omagato.rules", "packaging/gato-deck.service"]) fs.copyFileSync(path.join(ROOT, f), path.join(root, f))
  fs.cpSync(path.join(ROOT, "deck", "src"), path.join(root, "deck", "src"), { recursive: true })
  for (const f of ["deck/Cargo.toml", "deck/Cargo.lock"]) fs.copyFileSync(path.join(ROOT, f), path.join(root, f))
  return root
}
function writePin(root, { tag, source, sha }) {
  fs.writeFileSync(path.join(root, "deck", "gato-deck.pin"), `# test pin\ntag=${tag}\nsource=${source}\n${ARCH}=${sha}\n`)
}
const sourceHash = (root) => spawnSync("bash", [path.join(root, "setup.sh"), "--source-hash"], { encoding: "utf8" }).stdout.trim()

// ------------------------------------------------------------------ syntax and the plan

test("setup.sh and menu-entry.sh parse; shellcheck runs when installed", (t) => {
  for (const f of ["setup.sh", "menu-entry.sh"]) {
    const r = spawnSync("bash", ["-n", path.join(ROOT, f)], { encoding: "utf8" })
    assert.equal(r.status, 0, f + ": " + r.stderr)
  }
  if (spawnSync("shellcheck", ["--version"], { encoding: "utf8" }).status !== 0) return t.skip("shellcheck is not installed")
  const r = spawnSync("shellcheck", ["-S", "warning", path.join(ROOT, "setup.sh"), path.join(ROOT, "menu-entry.sh")], { encoding: "utf8" })
  assert.equal(r.status, 0, r.stdout + r.stderr)
})

test("--dry-run prints every step and changes nothing", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--dry-run"], s)
  assert.equal(r.status, 0, r.stderr)
  for (const step of ["== udev rule", "== daemon", "== gato command", "== user unit", "== menu rows", "== agent skill"]) assert.ok(r.stdout.includes(step), step)
  // Once the rule is installed (cutover done) setup says so instead of showing it again.
  if (!fs.existsSync(RULE_DST)) assert.ok(r.stdout.includes('ATTRS{idVendor}=="0fd9"'), "shows the udev rule before anything else")
  assert.ok(r.stdout.includes("dry run: nothing was changed"))
  assert.equal(calls(s), "", "no stub was run")
  assert.deepEqual(fs.readdirSync(s.home), [], "HOME untouched")
  assert.equal(fs.existsSync(s.menu), false, "menu file not created")
})

test("--remove --dry-run lists the removals and changes nothing", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--remove", "--dry-run"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.ok(r.stdout.startsWith("Gato setup: remove (dry run)"))
  assert.equal(calls(s), "")
})

test("no answer at the prompt means nothing is installed", () => {
  const s = sandbox()
  const r = run("setup.sh", [], s, { input: "" })
  assert.equal(r.status, 0, r.stderr)
  assert.equal(calls(s), "", "no pkexec, systemctl or curl ran")
  assert.deepEqual(fs.readdirSync(s.home), [], "HOME untouched")
  assert.equal(fs.existsSync(s.menu), false)
})

test("--only rejects an unknown step", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--only", "everything"], s)
  assert.equal(r.status, 2)
})

// ------------------------------------------------------------------ gato command and agent skill

const gatoLink = (s) => path.join(s.home, ".local", "bin", "gato")
const skillLink = (s) => path.join(s.home, ".claude", "skills", "gato")
function installedDaemon(s) {
  const bin = path.join(s.home, ".local", "bin")
  fs.mkdirSync(bin, { recursive: true })
  fs.writeFileSync(path.join(bin, "gato-deck"), "#!/bin/sh\n", { mode: 0o755 })
}

test("gato command: --dry-run names the link and the skill, and writes nothing", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--dry-run"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.ok(r.stdout.includes(`would: link ${gatoLink(s)} -> gato-deck`), r.stdout)
  assert.ok(r.stdout.includes(`would: link ${skillLink(s)} -> ${path.join(ROOT, "skills", "gato")}`), r.stdout)
  assert.deepEqual(fs.readdirSync(s.home), [], "HOME untouched")
})

test("gato command: --yes links ~/.local/bin/gato to gato-deck, idempotently", () => {
  const s = sandbox()
  installedDaemon(s)
  const r = run("setup.sh", ["--only", "gato", "--yes"], s)
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.equal(fs.lstatSync(gatoLink(s)).isSymbolicLink(), true)
  assert.equal(fs.readlinkSync(gatoLink(s)), "gato-deck")
  assert.equal(fs.existsSync(skillLink(s)), false, "the gato step never touches the skill")
  const again = run("setup.sh", ["--only", "gato", "--yes"], s)
  assert.equal(again.status, 0)
  assert.ok(again.stdout.includes("already linked"), again.stdout)
})

test("gato command: no answer links nothing; a missing daemon is a note, not a dangling link", () => {
  const s = sandbox()
  installedDaemon(s)
  run("setup.sh", ["--only", "gato"], s, { input: "" })
  assert.equal(fs.existsSync(gatoLink(s)), false)
  const s2 = sandbox()
  const r = run("setup.sh", ["--only", "gato", "--yes"], s2)
  assert.equal(r.status, 0)
  assert.ok(r.stdout.includes("run the daemon step first"), r.stdout)
  assert.equal(fs.existsSync(path.join(s2.home, ".local")), false)
})

test("gato command: a gato that is not a symlink, or points elsewhere, is never overwritten", () => {
  const s = sandbox()
  installedDaemon(s)
  fs.writeFileSync(gatoLink(s), "mine\n")
  const r = run("setup.sh", ["--only", "gato", "--yes"], s)
  assert.equal(r.status, 0)
  assert.ok(r.stdout.includes("not a symlink"), r.stdout)
  assert.equal(fs.readFileSync(gatoLink(s), "utf8"), "mine\n")
  fs.rmSync(gatoLink(s))
  fs.symlinkSync("/usr/bin/true", gatoLink(s))
  const r2 = run("setup.sh", ["--only", "gato", "--yes"], s)
  assert.ok(r2.stdout.includes("points elsewhere"), r2.stdout)
  assert.equal(fs.readlinkSync(gatoLink(s)), "/usr/bin/true")
})

test("gato command: --remove deletes only our own link", () => {
  const s = sandbox()
  installedDaemon(s)
  run("setup.sh", ["--only", "gato", "--yes"], s)
  run("setup.sh", ["--remove", "--only", "gato", "--yes"], s)
  assert.equal(fs.existsSync(gatoLink(s)), false)
  assert.ok(fs.existsSync(path.join(s.home, ".local", "bin", "gato-deck")), "the daemon stays")
  fs.writeFileSync(gatoLink(s), "mine\n")
  run("setup.sh", ["--remove", "--only", "gato", "--yes"], s)
  assert.equal(fs.readFileSync(gatoLink(s), "utf8"), "mine\n")
})

test("skill: linked into ~/.claude/skills only on yes", () => {
  const s = sandbox()
  const no = run("setup.sh", ["--only", "skill"], s, { input: "" })
  assert.equal(no.status, 0, no.stderr)
  assert.equal(fs.existsSync(path.join(s.home, ".claude")), false, "no answer = no")
  const n = run("setup.sh", ["--only", "skill"], s, { input: "n\n" })
  assert.equal(n.status, 0)
  assert.equal(fs.existsSync(path.join(s.home, ".claude")), false)
  const y = run("setup.sh", ["--only", "skill"], s, { input: "y\n" })
  assert.equal(y.status, 0, y.stdout + y.stderr)
  assert.equal(fs.readlinkSync(skillLink(s)), path.join(ROOT, "skills", "gato"))
  assert.ok(fs.existsSync(path.join(skillLink(s), "SKILL.md")))
})

test("skill: an existing directory or foreign link is left alone; --remove deletes only ours", () => {
  const s = sandbox()
  fs.mkdirSync(skillLink(s), { recursive: true })
  fs.writeFileSync(path.join(skillLink(s), "mine"), "x")
  const r = run("setup.sh", ["--only", "skill", "--yes"], s)
  assert.equal(r.status, 0)
  assert.ok(r.stdout.includes("not a symlink"), r.stdout)
  assert.ok(fs.existsSync(path.join(skillLink(s), "mine")))
  fs.rmSync(skillLink(s), { recursive: true })
  fs.symlinkSync(s.dir, skillLink(s))
  assert.ok(run("setup.sh", ["--only", "skill", "--yes"], s).stdout.includes("points elsewhere"))
  assert.equal(fs.readlinkSync(skillLink(s)), s.dir)
  run("setup.sh", ["--remove", "--only", "skill", "--yes"], s)
  assert.equal(fs.readlinkSync(skillLink(s)), s.dir, "a foreign link survives --remove")
  fs.rmSync(skillLink(s))
  run("setup.sh", ["--only", "skill", "--yes"], s)
  run("setup.sh", ["--remove", "--only", "skill", "--yes"], s)
  assert.equal(fs.existsSync(skillLink(s)), false)
})

// ------------------------------------------------------------------ udev

const RULES_SRC = path.join(ROOT, "packaging", "70-omagato.rules")

test("udev: --yes shows a private copy, then installs that same copy with pkexec and no shell (L8)", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--only", "udev", "--yes"], s)
  assert.equal(r.status, 0, r.stderr)
  const lines = calls(s).trim().split("\n")
  assert.equal(lines.length, 3, calls(s))
  assert.match(lines[0], /^pkexec \/usr\/bin\/install -Dm644 -- \S+ \/etc\/udev\/rules\.d\/70-omagato\.rules$/)
  assert.equal(lines[1], "pkexec /usr/bin/udevadm control --reload")
  assert.equal(lines[2], "pkexec /usr/bin/udevadm trigger --attr-match=idVendor=0fd9")
  for (const l of lines) assert.ok(!/(^| )(sh|bash|dash)( |$)|-c /.test(l), "no shell as root: " + l)
  const src = fs.readFileSync(RULES_SRC, "utf8")
  assert.equal(fs.readFileSync(path.join(s.dir, "installed.rules"), "utf8"), src, "installed == the checkout's rule")
  const shown = r.stdout.split("\n").filter((l) => l.startsWith("     | ")).map((l) => l.slice(7)).join("\n")
  assert.equal(shown + "\n", src, "what was printed is what root installed")
  const tmp = lines[0].split(" ")[4]
  assert.ok(tmp.startsWith(s.run + "/"), "the copy lives in $XDG_RUNTIME_DIR: " + tmp)
  assert.equal(fs.existsSync(tmp), false, "the copy is removed afterwards")
})

test("udev: the rule lists Stream Deck product ids only, from the crate the daemon uses (L8, H3)", () => {
  const rule = fs.readFileSync(RULES_SRC, "utf8")
  // The crate source is only there after a cargo build on this machine (not in a clean CI container):
  // then only the hard-coded list below is checked.
  const registry = path.join(process.env.CARGO_HOME || path.join(os.homedir(), ".cargo"), "registry/src")
  const crate = (fs.existsSync(registry) ? fs.readdirSync(registry, { withFileTypes: true }) : [])
    .flatMap((d) => (d.isDirectory() ? fs.readdirSync(path.join(registry, d.name)).filter((n) => n.startsWith("elgato-streamdeck-0.14")).map((n) => path.join(registry, d.name, n, "src/info.rs")) : []))
  const matches = rule.match(/ATTRS\{idProduct\}=="([0-9a-f|]+)"/g) || []
  assert.ok(matches.length >= 2, "usb and hidraw lines are both narrowed by product")
  const ids = new Set(matches.flatMap((m) => m.match(/"([^"]+)"/)[1].split("|")))
  for (const line of rule.split("\n").filter((l) => l.includes("TAG+=\"uaccess\""))) assert.ok(line.includes("idProduct"), line)
  // The rule must always carry exactly these 17 ids, so this check is not skipped without the cargo cache.
  const HARD = ["0060", "006d", "0063", "0090", "00b3", "00b8", "006c", "008f", "00ba", "0080", "00a5", "00b9", "00e4", "009a", "0086", "0084", "00c6"]
  assert.deepEqual([...ids].sort(), HARD.slice().sort(), "the 17 Stream Deck product ids")
  if (crate.length && fs.existsSync(crate[0])) {
    const want = [...fs.readFileSync(crate[0], "utf8").matchAll(/pub const PID_STREAMDECK\w+: u16 = 0x([0-9a-f]{4});/g)].map((m) => m[1])
    assert.ok(want.length >= 17)
    assert.deepEqual([...ids].sort(), want.sort(), "exactly the crate's product ids")
  }
})

test("udev: without GATO_SETUP_TEST the pkexec override is ignored (L9)", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--only", "udev", "--dry-run"], s, { env: { GATO_SETUP_TEST: "" } })
  assert.equal(r.status, 0, r.stderr)
  // Independent of /etc: the dry run names the helper it would use before any "already installed" check.
  assert.ok(r.stdout.includes("privilege helper: /usr/bin/pkexec\n"), r.stdout)
  assert.ok(!r.stdout.includes(s.bin), "the override is not used")
})

test("udev: no answer installs nothing and leaves no copy behind", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--only", "udev"], s, { input: "" })
  assert.equal(r.status, 0, r.stderr)
  assert.equal(calls(s), "")
  assert.deepEqual(fs.readdirSync(s.run), [], "temp copy cleaned up")
})

test("udev: --remove removes with /usr/bin/rm through pkexec, no shell", () => {
  const s = sandbox()
  fs.mkdirSync(path.join(s.dir, "etc-rules"))
  fs.writeFileSync(path.join(s.dir, "etc-rules", "70-omagato.rules"), "x\n")
  const r = run("setup.sh", ["--remove", "--only", "udev", "--yes"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.deepEqual(calls(s).trim().split("\n"), [
    "pkexec /usr/bin/rm -f -- /etc/udev/rules.d/70-omagato.rules",
    "pkexec /usr/bin/udevadm control --reload",
    "pkexec /usr/bin/udevadm trigger --attr-match=idVendor=0fd9",
  ])
})

test("udev: --remove exits 1 when pkexec rm fails, and when the udev reload fails", () => {
  for (const failing of ["rm", "udevadm"]) {
    const s = sandbox()
    fs.mkdirSync(path.join(s.dir, "etc-rules"))
    fs.writeFileSync(path.join(s.dir, "etc-rules", "70-omagato.rules"), "x\n")
    stub(s, "pkexec", `printf 'pkexec %s\\n' "$*" >> '${s.log}'\ncase "$1" in /usr/bin/${failing}) exit 1 ;; esac`)
    const r = run("setup.sh", ["--remove", "--only", "udev", "--yes"], s)
    assert.equal(r.status, 1, failing + ": " + r.stdout + r.stderr)
  }
})

test("curl download is bounded: redirects https-only, deadline, size cap (L7)", () => {
  const s = sandbox()
  const root = miniRoot(s)
  const bin = Buffer.from("not really a binary")
  fs.writeFileSync(path.join(s.dir, "serve"), bin)
  writePin(root, { tag: "v9.9.9", source: sourceHash(root), sha: sha256(bin) })
  const r = run(path.join(root, "setup.sh"), ["--only", "daemon", "--yes"], s)
  const curl = calls(s).split("\n").find((l) => l.startsWith("curl "))
  assert.ok(curl, r.stdout + r.stderr)
  for (const f of ["--proto =https", "--proto-redir =https", "--max-time 120", "--connect-timeout 10", "--max-filesize 67108864", "--max-redirs 3", "--tlsv1.2"]) assert.ok(curl.includes(f), f + " in " + curl)
})

// ------------------------------------------------------------------ daemon

test("daemon: a checksum mismatch is refused before anything runs", () => {
  const s = sandbox()
  const root = miniRoot(s)
  const payload = path.join(s.dir, "payload")
  fs.writeFileSync(payload, `#!/bin/sh\ntouch '${path.join(s.dir, "ran")}'\n`)
  writePin(root, { tag: "v9.9.9", source: sourceHash(root), sha: sha256(fs.readFileSync(payload)) })

  fs.writeFileSync(path.join(s.dir, "serve"), "tampered\n")
  const bad = run(path.join(s.dir, "root", "setup.sh"), ["--only", "daemon", "--yes"], s)
  assert.equal(bad.status, 1, bad.stdout + bad.stderr)
  assert.ok(bad.stdout.includes("sha256 mismatch"), bad.stdout)
  assert.equal(fs.existsSync(path.join(s.home, ".local", "bin", "gato-deck")), false, "nothing installed")
  assert.ok(calls(s).includes(`releases/download/v9.9.9/gato-deck-${ARCH}`), "fetched the pinned release URL")

  fs.copyFileSync(payload, path.join(s.dir, "serve"))
  const good = run(path.join(s.dir, "root", "setup.sh"), ["--only", "daemon", "--yes"], s)
  assert.equal(good.status, 0, good.stdout + good.stderr)
  const bin = path.join(s.home, ".local", "bin", "gato-deck")
  assert.ok(fs.readFileSync(bin).equals(fs.readFileSync(payload)), "installed the verified bytes")
  assert.ok(fs.statSync(bin).mode & 0o100, "executable only after the check")
  assert.equal(fs.existsSync(path.join(s.dir, "ran")), false, "the binary was never run by setup")
})

test("daemon: a pin for other sources falls back to a local cargo build", () => {
  const s = sandbox()
  const root = miniRoot(s)
  writePin(root, { tag: "v9.9.9", source: "0".repeat(64), sha: "1".repeat(64) })
  const cargo = path.join(s.home, ".cargo", "bin", "cargo")
  fs.mkdirSync(path.dirname(cargo), { recursive: true })
  fs.writeFileSync(cargo, `#!/bin/sh
case "$1" in --version) echo "cargo 0.0.0"; exit 0 ;; esac
printf 'cargo %s in %s\\n' "$*" "$PWD" >> '${s.log}'
mkdir -p "$CARGO_TARGET_DIR/release" && printf '#!/bin/sh\\n' > "$CARGO_TARGET_DIR/release/gato-deck"
`, { mode: 0o755 })
  const r = run(path.join(s.dir, "root", "setup.sh"), ["--only", "daemon", "--yes"], s)
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.ok(r.stdout.includes("sources changed"), r.stdout)
  const log = calls(s)
  assert.ok(log.includes("build --release --locked"), log)
  assert.ok(log.includes(path.join(root, "deck")), "builds in deck/")
  assert.equal(log.includes("curl"), false, "no download when the pin does not match")
  assert.ok(fs.existsSync(path.join(s.home, ".local", "bin", "gato-deck")))
})

test("daemon: --dry-run reports the release it would fetch, without fetching", () => {
  const s = sandbox()
  const root = miniRoot(s)
  writePin(root, { tag: "v9.9.9", source: sourceHash(root), sha: "2".repeat(64) })
  const r = run(path.join(s.dir, "root", "setup.sh"), ["--only", "daemon", "--dry-run"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.ok(r.stdout.includes("pinned release v9.9.9"), r.stdout)
  assert.ok(r.stdout.includes("would: download https://github.com/stewartjarod/gato/releases/download/v9.9.9/gato-deck-"))
  assert.equal(calls(s), "")
})

// ------------------------------------------------------------------ unit

test("unit: installs the unit, and enables it only with --enable-deck", () => {
  const s = sandbox()
  const r = run("setup.sh", ["--only", "unit", "--yes"], s)
  assert.equal(r.status, 0, r.stderr)
  const unit = path.join(s.home, ".config", "systemd", "user", "gato-deck.service")
  assert.ok(fs.readFileSync(unit).equals(fs.readFileSync(path.join(ROOT, "packaging", "gato-deck.service"))))
  assert.ok(r.stdout.includes("not enabled"), r.stdout)
  assert.ok(calls(s).includes("systemctl --user daemon-reload"))
  assert.equal(calls(s).includes("enable"), false, "not enabled without --enable-deck")

  fs.mkdirSync(path.join(s.home, ".local", "bin"), { recursive: true })
  fs.writeFileSync(path.join(s.home, ".local", "bin", "gato-deck"), "", { mode: 0o755 })
  const e = run("setup.sh", ["--only", "unit", "--yes", "--enable-deck"], s)
  assert.equal(e.status, 0, e.stderr)
  assert.ok(calls(s).includes("systemctl --user enable --now gato-deck.service"), calls(s))
})

test("unit: --remove stops, disables and deletes the unit", () => {
  const s = sandbox()
  run("setup.sh", ["--only", "unit", "--yes"], s)
  const unit = path.join(s.home, ".config", "systemd", "user", "gato-deck.service")
  assert.ok(fs.existsSync(unit))
  fs.writeFileSync(s.log, "")
  const r = run("setup.sh", ["--remove", "--only", "unit", "--yes"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.equal(fs.existsSync(unit), false)
  assert.ok(calls(s).includes("systemctl --user disable --now gato-deck.service"), calls(s))
})

// ------------------------------------------------------------------ menu (through setup.sh)

test("menu: --only menu --yes writes the rows into the menu file", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  fs.copyFileSync(FIXTURE, s.menu)
  const r = run("setup.sh", ["--only", "menu", "--yes"], s)
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.ok(fs.readFileSync(s.menu, "utf8").includes('"trigger.elgato.open"'))
})

// ------------------------------------------------------------------ menu-entry.sh round trip

const ELGATO_KEYS = [
  "trigger.elgato", "trigger.elgato.lights", "trigger.elgato.camera", "trigger.elgato.prompter-screen",
  "trigger.elgato.prompter-mirror", "trigger.elgato.prompter-window", "trigger.elgato.prompter-script",
  "trigger.elgato.prompter-playpause", "trigger.elgato.deck-next", "trigger.elgato.open",
]
const WHEN = "[[ -f ~/.config/omarchy/plugins/stewartjarod.gato/manifest.json ]]"
const isOldElgato = (l) => /^\s*"trigger\.elgato/.test(l) || /^\s*\/\/ Elgato gear/.test(l)
const isOurs = (l) => /stewartjarod\.gato/.test(l) || /(?:Oma)?Gato's Trigger > Elgato rows/.test(l)

function parseMenu(text) {
  const raw = text.replace(/^\s*\/\/[^\n]*(\n|$)/gm, "").replace(/,(\s*[}\]])/g, "$1")
  return JSON.parse(raw)
}
const backups = (s) => fs.readdirSync(path.dirname(s.menu)).filter((f) => f.startsWith("menu.jsonc.bak."))

test("menu-entry install replaces the old rows and leaves every other line byte-identical", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  fs.copyFileSync(FIXTURE, s.menu)
  const before = fs.readFileSync(FIXTURE, "utf8")
  const r = run("menu-entry.sh", ["install"], s)
  assert.equal(r.status, 0, r.stdout + r.stderr)
  const after = fs.readFileSync(s.menu, "utf8")

  assert.equal(after.includes("io.github.milofax"), false, "old plugin rows are gone")
  assert.equal(after.includes("lights-panel"), false)
  const kept = after.split("\n").filter((l) => !isOurs(l))
  assert.deepEqual(kept, before.split("\n").filter((l) => !isOldElgato(l)), "every other line is unchanged, in order")

  const managed = Object.keys(parseMenu(after)).filter((k) => k.startsWith("trigger.elgato")).sort()
  assert.deepEqual(managed, [...ELGATO_KEYS].sort())
  const data = parseMenu(after)
  assert.equal(data["trigger.elgato"].label, "Elgato")
  assert.deepEqual(data["trigger.elgato"].aliases, ["elgato", "lights", "keylight", "prompter", "streamdeck", "camera"])
  for (const k of ELGATO_KEYS.slice(1)) {
    assert.ok(data[k].when.startsWith(WHEN), k + " guarded by when")
  }
  assert.equal(data["trigger.elgato.lights"].action, "omarchy-shell stewartjarod.gato lightsToggle")
  assert.equal(data["trigger.elgato.open"].action, "omarchy-shell shell summon stewartjarod.gato '{}'")

  assert.equal(backups(s).length, 1)
  assert.equal(fs.readFileSync(path.join(path.dirname(s.menu), backups(s)[0]), "utf8"), before, "backup is the original")
})

test("menu-entry install twice is a no-op, and remove deletes only Gato's rows", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  fs.copyFileSync(FIXTURE, s.menu)
  const before = fs.readFileSync(FIXTURE, "utf8")
  assert.equal(run("menu-entry.sh", ["install"], s).status, 0)
  const once = fs.readFileSync(s.menu, "utf8")

  const again = run("menu-entry.sh", ["install"], s)
  assert.equal(again.status, 0)
  assert.ok(again.stdout.includes("already current"), again.stdout)
  assert.equal(fs.readFileSync(s.menu, "utf8"), once)
  assert.equal(backups(s).length, 1, "no backup for a no-op")

  const removed = run("menu-entry.sh", ["remove"], s)
  assert.equal(removed.status, 0, removed.stderr)
  const expected = before.split("\n").filter((l) => !isOldElgato(l)).join("\n")
  assert.equal(fs.readFileSync(s.menu, "utf8"), expected, "remove leaves the other lines exactly as they were")
  assert.equal(backups(s).length, 2)
  const again2 = run("menu-entry.sh", ["remove"], s)
  assert.ok(again2.stdout.includes("No Gato menu rows"), again2.stdout)
})

test("menu-entry refuses a menu file that does not parse, and leaves it alone", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  fs.writeFileSync(s.menu, "{ not json\n")
  const r = run("menu-entry.sh", ["install"], s)
  assert.equal(r.status, 1)
  assert.equal(fs.readFileSync(s.menu, "utf8"), "{ not json\n")
  assert.equal(backups(s).length, 0)
})

test("menu-entry creates the menu file when there is none", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  const nested = path.join(s.dir, "new", "extensions", "omarchy-menu.jsonc")
  const r = run("menu-entry.sh", ["install"], s, { env: { OMARCHY_MENU_EXTENSIONS: nested } })
  assert.equal(r.status, 0, r.stderr)
  assert.ok(Object.keys(parseMenu(fs.readFileSync(nested, "utf8"))).includes("trigger.elgato.open"))
})

// The rows are toggles: `checked:` greps the state file the plugin keeps, and a prompter mode row starts
// the mode or, when it is the running one, stops it. Run the real guard and action strings in bash.
test("menu toggles check the plugin's state file and flip prompter modes", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  fs.copyFileSync(FIXTURE, s.menu)
  assert.equal(run("menu-entry.sh", ["install"], s).status, 0)
  const data = parseMenu(fs.readFileSync(s.menu, "utf8"))
  const rt = fs.mkdtempSync(path.join(os.tmpdir(), "gato-rt-"))
  const bin = fs.mkdtempSync(path.join(os.tmpdir(), "gato-bin-"))
  const log = path.join(rt, "calls")
  fs.writeFileSync(path.join(bin, "omarchy-shell"), "#!/bin/sh\necho \"$2\" >> " + JSON.stringify(log) + "\n", { mode: 0o755 })
  const env = Object.assign({}, process.env, { XDG_RUNTIME_DIR: rt, PATH: bin + ":" + process.env.PATH })
  const bash = (cmd) => spawnSync("bash", ["-c", cmd], { env, encoding: "utf8" })
  const state = (text) => fs.writeFileSync(path.join(rt, "stewartjarod.gato.state"), text)

  state("lights=on\ncamera=off\nscreen=on\nprompter=mirror\nplaying=no\n")
  const checked = (k) => bash(data[k].checked).status === 0
  assert.equal(checked("trigger.elgato.lights"), true)
  assert.equal(checked("trigger.elgato.camera"), false)
  assert.equal(checked("trigger.elgato.prompter-screen"), true)
  assert.equal(checked("trigger.elgato.prompter-mirror"), true)
  assert.equal(checked("trigger.elgato.prompter-script"), false)
  // Play/pause only shows while the teleprompter runs.
  const playWhen = data["trigger.elgato.prompter-playpause"].when.replace(WHEN + " && ", "")
  assert.equal(bash(playWhen).status, 1)

  // Mirror is running: its row stops it and turns the screen off.
  assert.equal(bash(data["trigger.elgato.prompter-mirror"].action).status, 0)
  assert.deepEqual(fs.readFileSync(log, "utf8").trim().split("\n"), ["prompterStop", "prompterScreenOff"])
  // The teleprompter row starts its mode, screen first.
  fs.rmSync(log)
  assert.equal(bash(data["trigger.elgato.prompter-script"].action).status, 0)
  assert.deepEqual(fs.readFileSync(log, "utf8").trim().split("\n"), ["prompterScreenOn", "prompterTeleprompter"])
  // No state file yet (the plugin is not running): nothing is checked.
  fs.rmSync(path.join(rt, "stewartjarod.gato.state"))
  assert.equal(checked("trigger.elgato.lights"), false)
  fs.rmSync(rt, { recursive: true, force: true })
  fs.rmSync(bin, { recursive: true, force: true })
})

test("skill: --yes alone leaves ~/.claude untouched; --yes --with-skill links it", () => {
  const mk = () => {
    const s = sandbox()
    installedDaemon(s)
    stub(s, "cargo", "exit 1") // no working cargo: the daemon step has nothing to build
    return s
  }
  const s = mk()
  const r = run("setup.sh", ["--yes"], s)
  assert.equal(fs.existsSync(path.join(s.home, ".claude")), false, r.stdout)
  assert.ok(r.stdout.includes("--yes does not cover the skill"), r.stdout)
  const s2 = mk()
  const w = run("setup.sh", ["--yes", "--with-skill"], s2)
  assert.equal(fs.readlinkSync(skillLink(s2)), path.join(ROOT, "skills", "gato"), w.stdout)
})

test("skill: --dry-run applies the same --yes skip decision as a real run", () => {
  const would = (s) => `would: link ${skillLink(s)} -> ${path.join(ROOT, "skills", "gato")}`
  const s = sandbox()
  const skipped = run("setup.sh", ["--dry-run", "--yes"], s)
  assert.equal(skipped.status, 0, skipped.stderr)
  assert.ok(!skipped.stdout.includes(would(s)), skipped.stdout)
  assert.ok(skipped.stdout.includes("--yes does not cover the skill"), skipped.stdout)
  const withSkill = run("setup.sh", ["--dry-run", "--yes", "--with-skill"], s)
  assert.ok(withSkill.stdout.includes(would(s)), withSkill.stdout)
  const only = run("setup.sh", ["--dry-run", "--yes", "--only", "skill"], s)
  assert.ok(only.stdout.includes(would(s)), only.stdout)
  // Without --yes a real run asks, so the plan says what it would link.
  assert.ok(run("setup.sh", ["--dry-run"], s).stdout.includes(would(s)))
  assert.deepEqual(fs.readdirSync(s.home), [], "HOME untouched")
})

// ------------------------------------------------------------------ marker, temp dir, prompter snippet

test("menu-entry: the old and the new marker text are both replaced on install and removed on remove (P10)", { skip: !PY && "python3 is not installed" }, () => {
  for (const marker of ["OmaGato's", "Gato's"]) {
    const s = sandbox()
    fs.writeFileSync(s.menu, `{\n  // ${marker} Trigger > Elgato rows (stewartjarod.gato). Managed by menu-entry.sh: edit it there.\n  "trigger.elgato.lights": {"label":"x","action":"y"},\n  "other": {"label":"keep"},\n}\n`)
    const i = run("menu-entry.sh", ["install"], s)
    assert.equal(i.status, 0, i.stderr)
    const after = fs.readFileSync(s.menu, "utf8")
    assert.equal(after.split("\n").filter((l) => /Trigger > Elgato rows/.test(l)).length, 1, "one marker line: " + marker)
    assert.ok(after.includes('"other"'))
    const r = run("menu-entry.sh", ["remove"], s)
    assert.equal(r.status, 0, r.stderr)
    const gone = fs.readFileSync(s.menu, "utf8")
    assert.ok(!/Trigger > Elgato rows/.test(gone) && !gone.includes("trigger.elgato") && gone.includes('"other"'), gone)
  }
})

test("menu-entry works its temp file under $XDG_RUNTIME_DIR, not a shared /tmp (P6)", { skip: !PY && "python3 is not installed" }, () => {
  const s = sandbox()
  const stubbed = path.join(s.bin, "mktemp")
  fs.writeFileSync(stubbed, `#!/bin/sh\nprintf '%s\\n' "$*" >> '${path.join(s.dir, "mktemp.log")}'\nexec /usr/bin/mktemp "$@"\n`, { mode: 0o755 })
  const r = run("menu-entry.sh", ["install"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.ok(fs.readFileSync(path.join(s.dir, "mktemp.log"), "utf8").includes(s.run + "/"), "mktemp template under XDG_RUNTIME_DIR")
})

const ENV_SRC = path.join(ROOT, "resources", "prompter", "50-omarchy-prompter-drm.sh")
const envDst = (s) => path.join(s.home, ".config", "uwsm", "env.d", "50-omarchy-prompter-drm.sh")
function putEnv(s, content) {
  fs.mkdirSync(path.dirname(envDst(s)), { recursive: true })
  fs.writeFileSync(envDst(s), content)
}

test("remove: the prompter login snippet is offered only when it is Gato's copy, and --yes alone does not delete it (P10)", () => {
  const s = sandbox()
  putEnv(s, fs.readFileSync(ENV_SRC))
  const yes = run("setup.sh", ["--remove", "--only", "prompter-env", "--yes"], s)
  assert.equal(yes.status, 0, yes.stderr)
  assert.equal(fs.existsSync(envDst(s)), false, "--only prompter-env --yes is an explicit answer")
  putEnv(s, fs.readFileSync(ENV_SRC))
  const blanket = run("setup.sh", ["--remove", "--yes"], s)
  assert.ok(blanket.stdout.includes("--yes does not cover it"), blanket.stdout)
  assert.ok(fs.existsSync(envDst(s)), "blanket --yes keeps it")
  const withFlag = run("setup.sh", ["--remove", "--yes", "--with-prompter-env"], s)
  assert.equal(withFlag.status, 0, withFlag.stderr)
  assert.equal(fs.existsSync(envDst(s)), false)
  putEnv(s, fs.readFileSync(ENV_SRC))
  assert.ok(fs.existsSync(envDst(s)))
  run("setup.sh", ["--remove", "--only", "prompter-env"], s, { input: "n\n" })
  assert.ok(fs.existsSync(envDst(s)), "n keeps it")
  run("setup.sh", ["--remove", "--only", "prompter-env"], s, { input: "y\n" })
  assert.equal(fs.existsSync(envDst(s)), false, "interactive y removes it")
})

test("remove: a modified prompter login snippet is never offered", () => {
  const s = sandbox()
  putEnv(s, fs.readFileSync(ENV_SRC, "utf8") + "export MINE=1\n")
  const r = run("setup.sh", ["--remove", "--only", "prompter-env", "--yes", "--with-prompter-env"], s)
  assert.equal(r.status, 0, r.stderr)
  assert.ok(r.stdout.includes("differs"), r.stdout)
  assert.ok(fs.existsSync(envDst(s)))
})

// ------------------------------------------------------------------ gato-prompter-fix (L14)

function fixRun(s, id, input, extraEnv = {}) {
  stub(s, "omarchy", `printf 'omarchy %s\\n' "$*" >> '${s.log}'`)
  stub(s, "sudo", `printf 'sudo %s\\n' "$*" >> '${s.log}'`)
  return spawnSync("sh", [path.join(ROOT, "bin", "gato-prompter-fix"), id], {
    env: env(s, extraEnv), input, encoding: "utf8", cwd: s.dir,
  })
}
const fixMarkers = (s) => fs.readdirSync(s.run).filter((n) => n.startsWith("gato-prompter-fix.")).sort()

test("prompter fix: every fix says what it will do and changes nothing unless the answer is y or yes", () => {
  const cases = {
    packages: [/linux-headers/, /evdi-dkms/, /displaylink/, /AUR/, /DKMS/],
    service: [/sudo systemctl enable --now displaylink\.service/],
    "drm-env": [/AQ_DRM_DEVICES/, /\.config\/uwsm\/env\.d\/50-omarchy-prompter-drm\.sh/],
    "wl-mirror": [/wl-mirror/],
  }
  for (const [id, wants] of Object.entries(cases)) {
    for (const answer of ["", "n\n", "no\n", "\n", "yy\n", "sure\n"]) {
      const s = sandbox()
      const r = fixRun(s, id, answer + "\n")
      assert.ok(r.stdout.includes("Continue? [y/N]"), id + ": " + r.stdout)
      for (const w of wants) assert.match(r.stdout, w, id)
      assert.equal(calls(s), "", `${id} with ${JSON.stringify(answer)} ran something`)
      assert.equal(fs.existsSync(path.join(s.home, ".config")), false, `${id}: HOME untouched`)
      assert.deepEqual(fixMarkers(s), [], `${id}: no marker for a declined fix`)
      assert.equal(r.status, 1)
    }
  }
})

test("prompter fix: y runs exactly the announced commands and reports through the marker", () => {
  const run1 = (id, input) => { const s = sandbox(); const r = fixRun(s, id, input); return { s, r } }
  let { s, r } = run1("packages", "y\n\n")
  assert.equal(calls(s), "omarchy pkg add linux-headers\nomarchy pkg aur add evdi-dkms displaylink\n")
  assert.deepEqual(fixMarkers(s), ["gato-prompter-fix.complete"])
  assert.equal(r.status, 0)
  ;({ s } = run1("service", "yes\n\n"))
  assert.equal(calls(s), "sudo systemctl enable --now displaylink.service\n")
  ;({ s } = run1("wl-mirror", "y\n\n"))
  assert.equal(calls(s), "omarchy pkg add wl-mirror\n")
})

test("prompter fix: a failing command leaves the failed marker with its status", () => {
  const s = sandbox()
  stub(s, "omarchy", "exit 3")
  const r = spawnSync("sh", [path.join(ROOT, "bin", "gato-prompter-fix"), "wl-mirror"], { env: env(s), input: "y\n\n", encoding: "utf8", cwd: s.dir })
  assert.equal(r.status, 3)
  assert.equal(fs.readFileSync(path.join(s.run, "gato-prompter-fix.failed"), "utf8").trim(), "3")
})

test("prompter fix: drm-env installs a missing file, and an identical one is left as is", () => {
  const s = sandbox()
  const r = fixRun(s, "drm-env", "y\n\n")
  assert.equal(r.status, 0, r.stdout + r.stderr)
  assert.deepEqual(fs.readFileSync(envDst(s)), fs.readFileSync(ENV_SRC))
  assert.deepEqual(fixMarkers(s), ["gato-prompter-fix.complete"])
  const again = fixRun(s, "drm-env", "\n")
  assert.equal(again.status, 0)
  assert.ok(again.stdout.includes("identical"), again.stdout)
  assert.ok(!again.stdout.includes("Continue?"), "nothing to confirm")
})

test("prompter fix: a different drm-env file is shown as a diff and is replaced only on y", () => {
  const s = sandbox()
  putEnv(s, "export MINE=1\n")
  const no = fixRun(s, "drm-env", "n\n\n")
  assert.equal(no.status, 1)
  assert.ok(no.stdout.includes("differs") && no.stdout.includes("-export MINE=1"), no.stdout)
  assert.equal(fs.readFileSync(envDst(s), "utf8"), "export MINE=1\n", "kept without a y")
  const yes = fixRun(s, "drm-env", "y\n\n")
  assert.equal(yes.status, 0, yes.stdout + yes.stderr)
  assert.deepEqual(fs.readFileSync(envDst(s)), fs.readFileSync(ENV_SRC))
})

test("prompter fix: drm-env refuses when the env.d target is a symlink, and writes nothing through it", () => {
  const s = sandbox()
  const victim = path.join(s.dir, "victim.sh")
  fs.writeFileSync(victim, "keep\n")
  fs.mkdirSync(path.dirname(envDst(s)), { recursive: true })
  fs.symlinkSync(victim, envDst(s))
  const r = fixRun(s, "drm-env", "y\n\n")
  assert.equal(r.status, 1, r.stdout + r.stderr)
  assert.match(r.stdout, /is a symlink/)
  assert.ok(!r.stdout.includes("Continue?"), "nothing to confirm")
  assert.equal(fs.readFileSync(victim, "utf8"), "keep\n")
  assert.ok(fs.lstatSync(envDst(s)).isSymbolicLink(), "link untouched")
  assert.deepEqual(fixMarkers(s), ["gato-prompter-fix.failed"])
})

test("prompter fix: without XDG_RUNTIME_DIR the markers go to /tmp, matching PrompterService (P6)", () => {
  assert.ok(fs.readFileSync(path.join(ROOT, "bin", "gato-prompter-fix"), "utf8").includes('${XDG_RUNTIME_DIR:-/tmp}/gato-prompter-fix'))
  const qml = fs.readFileSync(path.join(ROOT, "PrompterService.qml"), "utf8")
  assert.equal((qml.match(/\$\{XDG_RUNTIME_DIR:-\/tmp\}\/gato-prompter-fix\./g) || []).length, 2)
  assert.ok(!/"\$XDG_RUNTIME_DIR\//.test(qml), "no bare $XDG_RUNTIME_DIR in a shell string")
})

test("helpers make their temp files under $XDG_RUNTIME_DIR (P6)", () => {
  for (const f of ["bin/gato-keylight", "menu-entry.sh", "setup.sh"]) {
    const src = fs.readFileSync(path.join(ROOT, f), "utf8")
    for (const line of src.split("\n").filter((l) => /\bmktemp\b/.test(l) && !l.trim().startsWith("#"))) {
      assert.ok(/XDG_RUNTIME_DIR:-\/tmp|RUNTIME_DIR/.test(line), f + ": " + line.trim())
    }
  }
})
