// Ported from io.github.milofax.keylights 1.4.4 (MIT, Milofax)
.pragma library

// Pure logic for the Key Lights sub-service: avahi output parsing, helper output parsing, merging known
// lights with what was seen, names and order, shared brightness and colour temperature, stepping and
// clamping, and the status object. No QML, no I/O. Tested by tests/lights.test.js.
// Contract: docs/INTERFACES.md ("Lights"). Temperatures are in mired, the light's own unit (143-344).

var MIRED_MIN = 143
var MIRED_MAX = 344
var KELVIN_MIN = 2900
var KELVIN_MAX = 7000
var KELVIN_STEP = 250
var BRIGHTNESS_MIN = 1
var BRIGHTNESS_MAX = 100
var BRIGHTNESS_STEP = 5
var DEFAULT_LABEL = "Key Light"
var NAME_MAX = 64
var ID_RE = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$/

// ---------------------------------------------------------------- small helpers

function isNum(v) { return typeof v === "number" && isFinite(v) }

function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)) }

function text(v) { return v === undefined || v === null ? "" : String(v) }

function isPort(v) { return isNum(v) && v >= 1 && v <= 65535 && Math.floor(v) === v }

// ---------------------------------------------------------------- output caps
// avahi output comes from anyone on the LAN, so no helper output reaches the shell whole: `cappedCommand` runs
// argv (as arguments, never re-parsed) under `timeout <seconds>` with its stdout through `head -c max+1`, and keeps
// the command's own exit code. One byte more than allowed makes a cut detectable (outputTruncated). The inner
// deadline ends the command itself, so it never outlives the caller's watchdog (which can only end this wrapper).
// Its stderr goes through `head -c STDERR_BYTES` the same way (plain POSIX sh: fd 6 carries stdout past the
// stderr pipe; fd 3 carries the exit code; fds 4 and 5 are the real stdout and stderr). Both sides keep draining
// after their cap (`cat >/dev/null`), so a chatty child is never killed by SIGPIPE and keeps its own exit code;
// only the deadline ends it.
var STDERR_BYTES = 65536
var CAP_SCRIPT =
  'm=$1; d=$2; shift 2; exec 4>&1 5>&2\n' +
  's=$( { { { timeout -k 2 "$d" "$@" 2>&1 >&6 3>&- 4>&- 5>&- 6>&-; echo $? >&3; } | { head -c ' + STDERR_BYTES +
  '; cat >/dev/null; } >&5; } 6>&1 | { head -c "$m" >&4; cat >/dev/null; }; } 3>&1 )\n' +
  'exit "${s:-1}"'

function cappedCommand(argv, maxBytes, seconds) {
  return ["sh", "-c", CAP_SCRIPT, "sh", String(Math.max(1, maxBytes | 0) + 1), String(Math.max(1, seconds | 0))].concat(argv)
}

function utf8Bytes(s) {
  var n = 0
  for (var i = 0; i < s.length; i++) {
    var c = s.charCodeAt(i)
    if (c < 0x80) n += 1
    else if (c < 0x800) n += 2
    else if (c >= 0xD800 && c <= 0xDBFF && i + 1 < s.length && (s.charCodeAt(i + 1) & 0xFC00) === 0xDC00) { n += 4; i++ }
    else n += 3
  }
  return n
}

// True when the output went past `maxBytes` (it was cut).
function outputTruncated(output, maxBytes) {
  return utf8Bytes(text(output)) > maxBytes
}

// The output up to its last newline: a cut line is never parsed.
function completeLines(output) {
  var t = text(output)
  return t.slice(0, t.lastIndexOf("\n") + 1)
}

// Only private IPv4 (RFC 1918 and link-local) is ever probed. Public addresses are refused.
function isPrivateIPv4(address) {
  var m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(text(address))
  if (!m) return false
  var o = [Number(m[1]), Number(m[2]), Number(m[3]), Number(m[4])]
  for (var i = 0; i < 4; i++) if (o[i] > 255) return false
  if (o[0] === 10) return true
  if (o[0] === 172) return o[1] >= 16 && o[1] <= 31
  if (o[0] === 192) return o[1] === 168
  return o[0] === 169 && o[1] === 254
}

// avahi-browse -p escapes bytes as \DDD (decimal). Runs of escapes are decoded as UTF-8.
function decodeAvahi(value) {
  return text(value).replace(/(?:\\\d{3})+/g, function (run) {
    var bytes = run.match(/\d{3}/g).map(Number)
    try {
      return decodeURIComponent(bytes.map(function (b) {
        return "%" + ("0" + (b & 255).toString(16)).slice(-2)
      }).join(""))
    } catch (e) {
      return String.fromCharCode.apply(null, bytes)
    }
  })
}

// Trims, strips control characters and caps the length. An empty result means "use the default".
function normalizeName(value) {
  return text(value).replace(/[\u0000-\u001f\u007f]/g, " ").trim().slice(0, NAME_MAX)
}

// ---------------------------------------------------------------- discovery and probe parsing

// Rows from `avahi-browse -rtp _elg._tcp` (active query; -t ends it after "all for now"). Only resolved IPv4 private addresses with a valid port count.
// The id is the TXT "id=" value; without it the host name stands in. One row per id.
function parseAvahi(output) {
  var rows = []
  var seen = {}
  text(output).split("\n").forEach(function (raw) {
    var f = raw.replace(/\r$/, "").split(";")
    if (f.length < 9 || f[0] !== "=" || f[2] !== "IPv4") return
    var address = f[7]
    var port = Number(f[8])
    var host = decodeAvahi(f[6])
    var idMatch = /"id=([^"]*)"/.exec(f.slice(9).join(";"))
    var id = text(idMatch ? idMatch[1] : host).trim()
    if (!ID_RE.test(id)) id = host
    if (!ID_RE.test(id) || !isPrivateIPv4(address) || !isPort(port)) return
    if (seen[id]) return
    seen[id] = true
    rows.push({
      discoveryId: id,
      label: normalizeName(decodeAvahi(f[3])) || DEFAULT_LABEL,
      address: address,
      port: port
    })
  })
  return rows
}

// A stored address is usable only when it is a private IPv4 and a real port.
function validAddress(address, port) { return isPrivateIPv4(address) && isPort(port) }

// Known lights that discovery did not see this round and that have a usable last address. A light that never
// reported a serial (id equals its advertised id) is left out: there would be nothing to check it against.
function addressOnly(rows, known, backoff) {
  var seen = {}
  ;(rows || []).forEach(function (r) { seen[r.discoveryId] = true })
  return (known || []).filter(function (e) {
    return e.id !== e.discoveryId && !seen[e.discoveryId] && !seen[e.id] && validAddress(e.address, e.port) &&
      !(backoff && backoff[e.id] && backoff[e.id].wait > 0)
  })
}

// ---- backoff for address-only probes. A failed address probe skips that light's address for the next
// 1, 2, 4, ... polls, capped at BACKOFF_MAX_POLLS (about 5 min at the 15 s idle poll). Pure: the service keeps
// the map { <known id>: { fails, wait } }.
var BACKOFF_MAX_POLLS = 20

function backoffWait(fails) {
  if (!isNum(fails) || fails < 1) return 0
  return Math.min(BACKOFF_MAX_POLLS, Math.pow(2, Math.min(fails, 10) - 1))
}

// New map after one poll. `probedIds`: discovery ids probed by address this poll. A light restored by
// address, or seen by discovery (reachable, via "discovery"), is dropped from the map; a probed light that
// stayed unreachable fails once more; a skipped one counts its wait down.
function updateBackoff(backoff, known, probedIds) {
  var out = {}
  var probed = {}
  ;(probedIds || []).forEach(function (id) { probed[id] = true })
  ;(known || []).forEach(function (e) {
    var cur = backoff && backoff[e.id]
    if (e.reachable === true) return
    if (probed[e.discoveryId]) {
      var fails = (cur ? cur.fails : 0) + 1
      out[e.id] = { fails: fails, wait: backoffWait(fails) }
    } else if (cur) {
      out[e.id] = { fails: cur.fails, wait: Math.max(0, cur.wait - 1) }
    }
  })
  return out
}

// Discovery ids probed by their last address only (passed to reconcile).
function addressOnlyIds(rows, known, backoff) {
  return addressOnly(rows, known, backoff).map(function (e) { return e.discoveryId })
}

// Probe targets: every discovered row, then the last known address of each known light discovery missed.
function probeTargets(rows, known, backoff) {
  var targets = (rows || []).map(function (r) { return { discoveryId: r.discoveryId, address: r.address, port: r.port } })
  addressOnly(rows, known, backoff).forEach(function (e) {
    targets.push({ discoveryId: e.discoveryId, address: e.address, port: e.port, quick: true })
  })
  return targets
}

// Output of `gato-keylight probe`. Null when the output is not what the helper promises.
function parseProbe(output) {
  var parsed
  try { parsed = JSON.parse(text(output).trim()) } catch (e) { return null }
  if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.devices)) return null
  var devices = []
  parsed.devices.forEach(function (d) {
    if (!d || typeof d.discoveryId !== "string" || !ID_RE.test(d.discoveryId)) return
    devices.push({
      id: typeof d.id === "string" && d.id !== "" ? d.id : d.discoveryId,
      discoveryId: d.discoveryId,
      address: text(d.address),
      port: Number(d.port),
      reachable: d.reachable === true,
      on: d.on === true,
      brightness: isNum(d.brightness) && d.brightness >= 0 ? Math.round(d.brightness) : -1,
      temperature: isNum(d.temperature) && d.temperature > 0 ? Math.round(d.temperature) : -1
    })
  })
  return {
    devices: devices,
    setupSupported: parsed.setupSupported === true,
    setupAvailable: parsed.setupAvailable === true
  }
}

// Output of `gato-keylight control`. Null when the output is not valid JSON of the right shape.
function parseControl(output) {
  var parsed
  try { parsed = JSON.parse(text(output).trim()) } catch (e) { return null }
  if (!parsed || !Array.isArray(parsed.results)) return null
  var results = []
  parsed.results.forEach(function (r) {
    if (!r || typeof r.id !== "string") return
    results.push({
      id: r.id,
      discoveryId: text(r.discoveryId),
      ok: r.ok === true,
      on: r.on === true,
      brightness: isNum(r.brightness) && r.brightness >= 0 ? Math.round(r.brightness) : -1,
      temperature: isNum(r.temperature) && r.temperature > 0 ? Math.round(r.temperature) : -1
    })
  })
  return { results: results, failures: Number(parsed.failures) || 0 }
}

// ---------------------------------------------------------------- known lights

// A known light: { id, discoveryId, label, address, port, reachable, on, brightness, temperature, lastSeen }.
// `id` is the serial (or the advertised id when the light never answered). Names are kept by id.
function blank(e) {
  return {
    id: e.id,
    discoveryId: e.discoveryId || e.id,
    label: normalizeName(e.label) || DEFAULT_LABEL,
    address: text(e.address),
    port: isPort(e.port) ? e.port : 0,
    via: "",
    reachable: false,
    on: false,
    brightness: -1,
    temperature: -1,
    lastSeen: 0
  }
}

function copyEntry(e) {
  var out = {}
  for (var k in e) out[k] = e[k]
  return out
}

// Lights remembered from lights.json: listed as unreachable until discovery sees them again.
function hydrate(stored) {
  var out = []
  var seen = {}
  ;(Array.isArray(stored) ? stored : []).forEach(function (s) {
    if (!s || typeof s.id !== "string" || !ID_RE.test(s.id) || seen[s.id]) return
    seen[s.id] = true
    var discovery = typeof s.discoveryId === "string" && ID_RE.test(s.discoveryId) ? s.discoveryId : s.id
    var entry = blank({ id: s.id, discoveryId: discovery, label: s.label })
    var port = s.port === undefined ? 9123 : s.port
    if (validAddress(s.address, port)) {
      entry.address = s.address
      entry.port = port
    }
    out.push(entry)
  })
  return out
}

// What lights.json keeps for each known light: identity, label and the last private address (no state).
function persistKnown(known) {
  return (known || []).map(function (e) {
    var out = { id: e.id, discoveryId: e.discoveryId, label: e.label }
    if (validAddress(e.address, e.port)) {
      out.address = e.address
      out.port = e.port
    }
    return out
  })
}

function sameLight(e, id, discoveryId) {
  return e.id === id || e.discoveryId === discoveryId || e.id === discoveryId || e.discoveryId === id
}

// Merge one probe (`devices`, read from the helper) and the discovery rows into the known list.
// Unseen known lights stay listed, marked unreachable. Returns a new array; the input is not changed.
// `addressIds`: discovery ids that were probed only by their stored address. Such a device counts only when
// it answers with the known serial (then the light is restored, via "address"); any other answer is ignored.
function reconcile(known, rows, devices, nowMs, addressIds) {
  var byAddress = {}
  ;(addressIds || []).forEach(function (id) { byAddress[id] = true })
  var labels = {}
  ;(rows || []).forEach(function (r) { labels[r.discoveryId] = r.label })
  var out = (known || []).map(copyEntry)
  var matched = out.map(function () { return false })

  ;(devices || []).forEach(function (d) {
    var index = -1
    var addressProbe = byAddress[d.discoveryId] === true
    for (var i = 0; i < out.length; i++) {
      // An address probe belongs to the light whose stored address was probed, and to nobody else.
      if (addressProbe ? out[i].discoveryId === d.discoveryId : sameLight(out[i], d.id, d.discoveryId)) { index = i; break }
    }
    if (index < 0 && addressProbe) return
    if (index < 0) {
      out.push(blank({ id: d.id, discoveryId: d.discoveryId, label: DEFAULT_LABEL }))
      matched.push(false)
      index = out.length - 1
    }
    var e = out[index]
    var viaAddress = addressProbe
    if (viaAddress && d.id !== e.id) return
    matched[index] = true
    if (labels[d.discoveryId]) e.label = labels[d.discoveryId]
    if (!viaAddress && validAddress(d.address, d.port)) {
      e.address = d.address
      e.port = d.port
    }
    e.reachable = d.reachable === true
    e.via = e.reachable ? (viaAddress ? "address" : "discovery") : ""
    if (e.reachable) {
      e.on = d.on === true
      e.brightness = d.brightness >= 0 ? d.brightness : e.brightness
      e.temperature = d.temperature > 0 ? d.temperature : e.temperature
      e.lastSeen = nowMs
    }
  })

  out.forEach(function (e, i) { if (!matched[i]) { e.reachable = false; e.via = "" } })
  return out
}

// Targets for a control command: reachable lights, optionally only the ids given (null = all).
function targetsFor(known, ids) {
  return (known || []).filter(function (e) {
    return e.reachable && (ids === null || ids === undefined || ids.indexOf(e.id) >= 0)
  }).map(function (e) {
    return { id: e.id, discoveryId: e.discoveryId, name: e.label || DEFAULT_LABEL, address: e.address, port: e.port }
  })
}

// Show the new state before the helper answers. action: on | off | toggle | brightness | temperature.
// `value` is a percent for brightness and kelvin for temperature.
function applyOptimistic(known, ids, action, value) {
  return (known || []).map(function (e) {
    if (ids.indexOf(e.id) < 0) return e
    var n = copyEntry(e)
    if (action === "on") n.on = true
    else if (action === "off") n.on = false
    else if (action === "toggle") n.on = !n.on
    else if (action === "brightness") n.brightness = clampBrightness(value)
    else if (action === "temperature") n.temperature = kelvinToMired(value)
    return n
  })
}

function findResult(results, e) {
  for (var i = 0; i < results.length; i++) {
    var r = results[i]
    if (r.id === e.id || r.discoveryId === e.discoveryId || r.id === e.discoveryId || r.discoveryId === e.id) return r
  }
  return null
}

// Apply a control result. A failed light turns unreachable and keeps its last values.
function applyResults(known, results, nowMs) {
  return (known || []).map(function (e) {
    var r = findResult(results || [], e)
    if (!r) return e
    var n = copyEntry(e)
    n.reachable = r.ok === true
    if (n.reachable) {
      n.on = r.on === true
      if (r.brightness >= 0) n.brightness = r.brightness
      if (r.temperature > 0) n.temperature = r.temperature
      n.lastSeen = nowMs
    }
    return n
  })
}

// ---------------------------------------------------------------- names and order

// Display order: lights in `order` first (by position), the rest after them by label, then id.
function sortKnown(known, order) {
  var list = Array.isArray(order) ? order : []
  var rank = function (e) {
    var i = list.indexOf(e.id)
    return i < 0 ? list.length : i
  }
  return (known || []).slice().sort(function (a, b) {
    var ra = rank(a)
    var rb = rank(b)
    if (ra !== rb) return ra - rb
    if (a.label !== b.label) return a.label < b.label ? -1 : 1
    return a.id < b.id ? -1 : (a.id > b.id ? 1 : 0)
  })
}

function displayName(entry, names) {
  var custom = names && typeof names[entry.id] === "string" ? normalizeName(names[entry.id]) : ""
  return custom || entry.label || DEFAULT_LABEL
}

// Public view for the tab and IPC snapshot: no addresses, no ports. `via` is "address" for a light restored
// from its last address (the row says so), else "discovery" or "".
function lightsView(known, names, order) {
  return sortKnown(known, order).map(function (e) {
    return {
      id: e.id,
      name: displayName(e, names),
      on: e.reachable === true && e.on === true,
      brightness: e.brightness,
      temperature: e.temperature,
      reachable: e.reachable === true,
      via: e.reachable === true ? text(e.via) : ""
    }
  })
}

// Rename: an empty name removes the custom name, so the light shows its discovered label again.
function renamed(names, id, name) {
  var out = {}
  for (var k in (names || {})) out[k] = names[k]
  var clean = normalizeName(name)
  if (clean) out[id] = clean
  else delete out[id]
  return out
}

// Move the item at `from` to `to`. Returns a new array; out-of-range or equal indexes return a copy.
function moveItem(list, from, to) {
  var values = (list || []).slice()
  var a = Math.round(Number(from))
  var b = Math.round(Number(to))
  if (!isNum(a) || !isNum(b) || a < 0 || a >= values.length || b < 0 || b >= values.length || a === b) return values
  var moving = values.splice(a, 1)[0]
  values.splice(b, 0, moving)
  return values
}

// Parse the one-time import from ~/.config/omarchy/keylights/preferences.json (read only, never written).
// Shape: {version:1, lights:{<id>:{discoveryId, name, order}}}. Null when the file is not usable.
function parsePreferences(content) {
  var parsed
  try { parsed = JSON.parse(text(content)) } catch (e) { return null }
  if (!parsed || parsed.version !== 1 || !parsed.lights || typeof parsed.lights !== "object" || Array.isArray(parsed.lights)) return null
  var entries = []
  Object.keys(parsed.lights).forEach(function (id) {
    var p = parsed.lights[id]
    if (!ID_RE.test(id) || !p || typeof p.name !== "string" || !isNum(p.order)) return
    var name = normalizeName(p.name)
    if (!name) return
    var discovery = typeof p.discoveryId === "string" && ID_RE.test(p.discoveryId) ? p.discoveryId : id
    entries.push({ id: id, discoveryId: discovery, name: name, order: p.order })
  })
  entries.sort(function (a, b) { return a.order - b.order || (a.id < b.id ? -1 : 1) })
  var names = {}
  entries.forEach(function (e) { names[e.id] = e.name })
  return {
    names: names,
    order: entries.map(function (e) { return e.id }),
    known: entries.map(function (e) { return { id: e.id, discoveryId: e.discoveryId, label: e.name } })
  }
}

// Import merges under what is already stored: an existing rename or an existing known light wins.
function mergeImport(stored, imported) {
  var names = {}
  for (var k in (imported.names || {})) names[k] = imported.names[k]
  for (var s in (stored.names || {})) names[s] = stored.names[s]
  var order = (Array.isArray(stored.order) && stored.order.length) ? stored.order : imported.order
  var known = (Array.isArray(stored.known) ? stored.known : []).slice()
  imported.known.forEach(function (k) {
    if (!known.some(function (e) { return e && e.id === k.id })) known.push(k)
  })
  return { names: names, order: order, known: known }
}

// ---------------------------------------------------------------- summary of shared settings

// Over the reachable lights only. brightness and temperature are the shared value when every reachable
// light agrees, else -1 (Mixed). avgBrightness and avgMired are the means, used when Mixed and as the base
// for a step; -1 when no reachable light reports the value.
function summary(known) {
  var reach = (known || []).filter(function (e) { return e.reachable === true })
  var onCount = reach.filter(function (e) { return e.on === true }).length
  var bs = reach.map(function (e) { return e.brightness }).filter(function (v) { return v >= 0 })
  var ts = reach.map(function (e) { return e.temperature }).filter(function (v) { return v > 0 })
  var mixed = function (xs) { return xs.length > 1 && xs.some(function (v) { return v !== xs[0] }) }
  var mean = function (xs) {
    if (!xs.length) return -1
    return Math.round(xs.reduce(function (a, v) { return a + v }, 0) / xs.length)
  }
  return {
    total: (known || []).length,
    reachable: reach.length,
    onCount: onCount,
    anyOn: onCount > 0,
    brightness: bs.length && !mixed(bs) ? bs[0] : -1,
    brightnessMixed: mixed(bs),
    temperature: ts.length && !mixed(ts) ? ts[0] : -1,
    temperatureMixed: mixed(ts),
    avgBrightness: mean(bs),
    avgMired: mean(ts)
  }
}

// The base for a relative step: the shared value, or the average when Mixed. -1 when nothing is reachable.
// kind: "brightness" (percent) or "temperature" (kelvin).
function baseOf(known, kind) {
  var s = summary(known)
  if (kind === "brightness") return s.brightness >= 0 ? s.brightness : s.avgBrightness
  if (s.temperature > 0) return miredToKelvin(s.temperature)
  return s.avgMired > 0 ? miredToKelvin(s.avgMired) : -1
}

// ---------------------------------------------------------------- stepping and clamping

function clampBrightness(v) {
  if (!isNum(v)) return 50
  return clamp(Math.round(v), BRIGHTNESS_MIN, BRIGHTNESS_MAX)
}

// dir: +1 brighter, -1 dimmer. A non-numeric base is treated as 50 (callers check for -1 first).
function stepBrightness(current, dir) {
  var base = isNum(current) && current >= 0 ? current : 50
  return clampBrightness(base + (dir > 0 ? BRIGHTNESS_STEP : -BRIGHTNESS_STEP))
}

function clampKelvin(v) {
  if (!isNum(v)) return 4500
  return clamp(Math.round(v), KELVIN_MIN, KELVIN_MAX)
}

// Kelvin to the light's mired, clamped to the 143-344 mired range the light accepts.
function kelvinToMired(k) {
  if (!isNum(k) || k <= 0) return MIRED_MAX
  return clamp(Math.round(1000000 / k), MIRED_MIN, MIRED_MAX)
}

function miredToKelvin(m) {
  if (!isNum(m) || m <= 0) return Math.round(1000000 / MIRED_MIN)
  return Math.round(1000000 / clamp(Math.round(m), MIRED_MIN, MIRED_MAX))
}

// dir: +1 cooler (higher kelvin), -1 warmer (lower kelvin). Clamped to 2900-7000 K.
function stepKelvin(current, dir) {
  var base = isNum(current) && current > 0 ? current : 4500
  return clampKelvin(base + (dir > 0 ? KELVIN_STEP : -KELVIN_STEP))
}

// ---------------------------------------------------------------- status object

function plural(n) { return n === 1 ? "light" : "lights" }

// The status object (docs/INTERFACES.md). Input:
//   known: known lights; discovered: a full discovery+probe has finished; lookupError: last lookup failed;
//   setupAvailable: a factory-reset light is in range; lastSeen: epoch ms a light last answered.
// Degraded only when a known light is unreachable (it tints the bar icon and shows its fix).
function status(input) {
  var i = input || {}
  var known = i.known || []
  var lastSeen = isNum(i.lastSeen) && i.lastSeen > 0 ? Math.floor(i.lastSeen) : 0
  var s = summary(known)
  var total = known.length
  var out = function (state, summaryText, problem, fix) {
    return { state: state, summary: summaryText, problem: problem, fix: fix, lastSeen: lastSeen }
  }
  var refreshFix = "Check the light has power and is on this Wi-Fi network, then press R"

  if (i.lookupError) return out("unavailable", "Key Lights unavailable", i.lookupError, "Install avahi, curl and jq, then press R")
  if (!i.discovered) return out("unavailable", "Looking for Key Lights", "", "")
  if (total === 0) {
    if (i.setupAvailable) return out("missing", "A factory-reset Key Light is in range", "", "Press s to set it up")
    return out("missing", "No Key Lights found", "", "Power a Key Light on and press R")
  }
  if (s.reachable === 0) return out("degraded", total + " " + plural(total) + ", none reachable", "No Key Light is reachable", refreshFix)
  if (s.reachable < total) {
    return out("degraded", s.reachable + " of " + total + " " + plural(total) + " reachable",
      (total - s.reachable) + " Key " + (total - s.reachable === 1 ? "Light" : "Lights") + " not reachable", refreshFix)
  }
  return out("ok", total + " " + plural(total) + ", " + (s.onCount === 0 ? "all off" : s.onCount + " on"), "", "")
}

// ---------------------------------------------------------------- exports

if (typeof module !== "undefined") {
  module.exports = { STDERR_BYTES: STDERR_BYTES,
    cappedCommand: cappedCommand, outputTruncated: outputTruncated, completeLines: completeLines,
    MIRED_MIN: MIRED_MIN, MIRED_MAX: MIRED_MAX, KELVIN_MIN: KELVIN_MIN, KELVIN_MAX: KELVIN_MAX,
    KELVIN_STEP: KELVIN_STEP, BRIGHTNESS_STEP: BRIGHTNESS_STEP, DEFAULT_LABEL: DEFAULT_LABEL,
    isPrivateIPv4: isPrivateIPv4,
    decodeAvahi: decodeAvahi,
    normalizeName: normalizeName,
    parseAvahi: parseAvahi,
    probeTargets: probeTargets,
    addressOnlyIds: addressOnlyIds,
    backoffWait: backoffWait,
    updateBackoff: updateBackoff,
    BACKOFF_MAX_POLLS: BACKOFF_MAX_POLLS,
    parseProbe: parseProbe,
    parseControl: parseControl,
    hydrate: hydrate,
    persistKnown: persistKnown,
    reconcile: reconcile,
    targetsFor: targetsFor,
    applyOptimistic: applyOptimistic,
    applyResults: applyResults,
    sortKnown: sortKnown,
    displayName: displayName,
    lightsView: lightsView,
    renamed: renamed,
    moveItem: moveItem,
    parsePreferences: parsePreferences,
    mergeImport: mergeImport,
    summary: summary,
    baseOf: baseOf,
    clampBrightness: clampBrightness,
    stepBrightness: stepBrightness,
    kelvinToMired: kelvinToMired,
    miredToKelvin: miredToKelvin,
    clampKelvin: clampKelvin,
    stepKelvin: stepKelvin,
    status: status
  }
}
