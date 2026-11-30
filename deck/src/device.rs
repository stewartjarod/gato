//! The device layer. The daemon talks to decks only through [`Device`]: a hardware
//! implementation over `elgato-streamdeck`, and an in-process fake that writes rendered
//! images to a directory (for `--fake`, the tests and development).
//!
//! Each opened device gets one thread that owns it. Commands from the daemon are applied
//! between polls, so no locking is needed around the HID handle.

use crate::daemon::Ev;
use crate::model::{kind_name, Layout};
use elgato_streamdeck::images::convert_image_with_format;
use elgato_streamdeck::info::{Kind, ELGATO_VENDOR_ID};
use elgato_streamdeck::{StreamDeck, StreamDeckInput};
use hidapi::HidApi;
use image::{DynamicImage, RgbImage};
use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

/// A raw input decoded from the hardware, before it is mapped to protocol controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawInput {
    /// LCD key, or pedal on the Pedal model (`index` counts from 0).
    Button { index: u8, down: bool },
    /// Dial press.
    Dial { index: u8, down: bool },
    /// Dial rotation: positive is clockwise.
    Twist { index: u8, delta: i8 },
    /// Touch-strip tap at `x` (strip pixels).
    StripTap { x: u16 },
    /// Touch-strip swipe from `from` to `to` (strip pixels).
    StripSwipe { from: u16, to: u16 },
}

/// A command for a device thread.
#[derive(Debug)]
pub enum DevCmd {
    Brightness(u8),
    /// Key image at the model's key size. Takes effect on the next `Flush`.
    Key(u8, RgbImage),
    /// Strip (Plus / Plus XL) or info bar (Neo) image at the model's logical LCD size.
    Lcd(RgbImage),
    Flush,
}

/// A deck the daemon can drive.
pub trait Device: Send {
    /// Apply one command. An error means the device is gone.
    fn apply(&mut self, cmd: DevCmd) -> Result<(), String>;
    /// Wait up to `timeout` for input. An error means the device is gone.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<RawInput>, String>;
}

/// Start the thread that owns `dev`. Inputs and the thread's exit are reported on `events`
/// tagged with `serial` and `gen`. Drop the returned sender to stop the thread.
pub fn spawn_device_thread(
    mut dev: Box<dyn Device>,
    serial: String,
    gen: u64,
    events: Sender<Ev>,
) -> Sender<DevCmd> {
    let (tx, rx) = mpsc::channel::<DevCmd>();
    thread::spawn(move || {
        let gone = |error: String| {
            let _ = events.send(Ev::DeviceGone {
                serial: serial.clone(),
                gen,
                error,
            });
        };
        loop {
            loop {
                match rx.try_recv() {
                    Ok(cmd) => {
                        if let Err(e) = dev.apply(cmd) {
                            return gone(e);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            match dev.poll(Duration::from_millis(15)) {
                Ok(inputs) => {
                    for input in inputs {
                        let ev = Ev::DeviceInput {
                            serial: serial.clone(),
                            gen,
                            input,
                        };
                        if events.send(ev).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => return gone(e),
            }
        }
    });
    tx
}

/// Errors from opening a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// Another process has the device open.
    Busy(String),
    /// This user may not access the device node.
    Permission(String),
    Other(String),
}

/// Availability of a device found by a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// Another process holds the device (for example streamdeck-ui claiming it over libusb).
    Busy,
    Permission,
    /// The USB device is present but has no HID node (its kernel HID driver is detached).
    /// A replug or re-probe brings the hidraw node back.
    NoHid,
}

/// A deck found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub serial: String,
    pub kind: Kind,
    pub availability: Availability,
}

/// Finds decks and opens them. `scan` must not open devices, so that `--list` never disturbs
/// the device owner.
pub trait Enumerator: Send {
    fn scan(&mut self) -> Vec<Found>;
    fn open(&mut self, serial: &str) -> Result<Box<dyn Device>, OpenError>;
}

/// Real hardware through hidapi.
pub struct HidEnumerator {
    api: HidApi,
    /// serial -> (kind, hidraw path), refreshed by `scan`.
    known: HashMap<String, (Kind, String)>,
}

impl HidEnumerator {
    pub fn new() -> Result<HidEnumerator, String> {
        let api = HidApi::new().map_err(|e| format!("hidapi: {e}"))?;
        Ok(HidEnumerator {
            api,
            known: HashMap::new(),
        })
    }
}

impl Enumerator for HidEnumerator {
    fn scan(&mut self) -> Vec<Found> {
        let _ = self.api.refresh_devices();
        let mut found: Vec<Found> = Vec::new();
        self.known.clear();
        for info in self.api.device_list() {
            if info.vendor_id() != ELGATO_VENDOR_ID {
                continue;
            }
            let (Some(kind), Some(serial)) = (
                Kind::from_vid_pid(info.vendor_id(), info.product_id()),
                info.serial_number(),
            ) else {
                continue;
            };
            let serial = serial.to_string();
            if serial.is_empty() || self.known.contains_key(&serial) {
                continue;
            }
            let path = info.path().to_string_lossy().to_string();
            let availability = availability_of(&path);
            self.known.insert(serial.clone(), (kind, path));
            found.push(Found {
                serial,
                kind,
                availability,
            });
        }
        let extra = usb_only_decks(&found);
        found.extend(extra);
        found
    }

    fn open(&mut self, serial: &str) -> Result<Box<dyn Device>, OpenError> {
        let (kind, path) = self
            .known
            .get(serial)
            .cloned()
            .ok_or_else(|| OpenError::Other("device vanished".into()))?;
        match availability_of(&path) {
            Availability::Permission => return Err(OpenError::Permission(path)),
            Availability::Busy => return Err(OpenError::Busy(path)),
            Availability::Available | Availability::NoHid => {}
        }
        let deck = StreamDeck::connect(&self.api, kind, serial).map_err(|e| {
            let msg = e.to_string();
            let lower = msg.to_ascii_lowercase();
            if lower.contains("permission") || lower.contains("access") {
                OpenError::Permission(msg)
            } else {
                OpenError::Other(msg)
            }
        })?;
        Ok(Box::new(Hardware::new(deck, Layout::of(kind))))
    }
}

/// Elgato decks that have no hidraw node, read from sysfs. A deck claimed over libusb by another
/// process (streamdeck-ui) shows as `Busy`; one with no HID driver bound shows as `NoHid`.
/// Decks that hidapi already listed are skipped.
pub fn usb_only_decks(listed: &[Found]) -> Vec<Found> {
    const SYSFS: &str = "/sys/bus/usb/devices";
    let mut out: Vec<Found> = Vec::new();
    let Ok(entries) = std::fs::read_dir(SYSFS) else {
        return out;
    };
    let read = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
    };
    for dev in entries.flatten() {
        let path = dev.path();
        if read(&path.join("idVendor")).as_deref() != Some("0fd9") {
            continue;
        }
        let Some(pid) =
            read(&path.join("idProduct")).and_then(|p| u16::from_str_radix(&p, 16).ok())
        else {
            continue;
        };
        let Some(kind) = Kind::from_vid_pid(ELGATO_VENDOR_ID, pid) else {
            continue;
        };
        let Some(serial) = read(&path.join("serial")).filter(|s| !s.is_empty()) else {
            continue;
        };
        if listed.iter().chain(out.iter()).any(|f| f.serial == serial) {
            continue;
        }
        // Interfaces are named `<dev>:<config>.<n>`; look at the HID ones.
        let prefix = format!("{}:", dev.file_name().to_string_lossy());
        let Ok(children) = std::fs::read_dir(&path) else {
            continue;
        };
        let mut busy = false;
        let mut seen_hid = false;
        for child in children.flatten() {
            if !child.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            if read(&child.path().join("bInterfaceClass")).as_deref() != Some("03") {
                continue;
            }
            seen_hid = true;
            let driver = std::fs::read_link(child.path().join("driver"))
                .ok()
                .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_string()));
            busy |= driver.as_deref() == Some("usbfs");
        }
        if seen_hid {
            let availability = if busy {
                Availability::Busy
            } else {
                Availability::NoHid
            };
            out.push(Found {
                serial,
                kind,
                availability,
            });
        }
    }
    out
}

/// Whether a hidraw node can be used by this process, and whether someone else holds it.
pub fn availability_of(path: &str) -> Availability {
    if let Ok(c) = CString::new(path) {
        // SAFETY: plain libc call on a valid C string.
        let rc = unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK) };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES) {
            return Availability::Permission;
        }
    }
    if !holders_of(path).is_empty() {
        return Availability::Busy;
    }
    Availability::Available
}

/// Pids other than ours that have `path` open, read from `/proc`.
pub fn holders_of(path: &str) -> Vec<u32> {
    let me = std::process::id();
    let mut pids = Vec::new();
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let held = fds.flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .map(|t| t == Path::new(path))
                .unwrap_or(false)
        });
        if held {
            pids.push(pid);
        }
    }
    pids
}

/// A real deck over `elgato-streamdeck`.
pub struct Hardware {
    deck: StreamDeck,
    layout: Layout,
    buttons: Vec<bool>,
    dials: Vec<bool>,
}

impl Hardware {
    pub fn new(deck: StreamDeck, layout: Layout) -> Hardware {
        let buttons = vec![false; usize::from(layout.keys) + usize::from(layout.pedals)];
        let dials = vec![false; usize::from(layout.dials)];
        Hardware {
            deck,
            layout,
            buttons,
            dials,
        }
    }
}

impl Device for Hardware {
    fn apply(&mut self, cmd: DevCmd) -> Result<(), String> {
        let res = match cmd {
            DevCmd::Brightness(p) => self.deck.set_brightness(p),
            DevCmd::Key(i, img) => self.deck.set_button_image(i, DynamicImage::ImageRgb8(img)),
            DevCmd::Lcd(img) => match self.layout.kind.lcd_image_format() {
                Some(fmt) => match convert_image_with_format(fmt, DynamicImage::ImageRgb8(img)) {
                    Ok(data) => self.deck.write_lcd_fill(&data),
                    Err(e) => return Err(format!("lcd image: {e}")),
                },
                None => return Ok(()),
            },
            DevCmd::Flush => self.deck.flush(),
        };
        res.map_err(|e| e.to_string())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<RawInput>, String> {
        let input = self
            .deck
            .read_input(Some(timeout))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        match input {
            StreamDeckInput::NoData => {}
            StreamDeckInput::ButtonStateChange(states) => {
                for (i, now) in states.iter().enumerate() {
                    if let Some(was) = self.buttons.get_mut(i) {
                        if was != now {
                            *was = *now;
                            out.push(RawInput::Button {
                                index: i as u8,
                                down: *now,
                            });
                        }
                    }
                }
            }
            StreamDeckInput::EncoderStateChange(states) => {
                for (i, now) in states.iter().enumerate() {
                    if let Some(was) = self.dials.get_mut(i) {
                        if was != now {
                            *was = *now;
                            out.push(RawInput::Dial {
                                index: i as u8,
                                down: *now,
                            });
                        }
                    }
                }
            }
            StreamDeckInput::EncoderTwist(deltas) => {
                for (i, d) in deltas.iter().enumerate() {
                    if *d != 0 {
                        out.push(RawInput::Twist {
                            index: i as u8,
                            delta: *d,
                        });
                    }
                }
            }
            StreamDeckInput::TouchScreenPress(x, _)
            | StreamDeckInput::TouchScreenLongPress(x, _) => {
                out.push(RawInput::StripTap { x });
            }
            StreamDeckInput::TouchScreenSwipe((x0, _), (x1, _)) => {
                out.push(RawInput::StripSwipe { from: x0, to: x1 })
            }
        }
        Ok(out)
    }
}

/// Writes rendered images to `<dir>/<serial>/` as PNG and reads inputs from a channel.
/// Used by `--fake` and the tests; it behaves like a deck whose buttons are pressed by the test.
pub struct Fake {
    dir: PathBuf,
    inputs: Receiver<RawInput>,
    pub brightness: u8,
}

impl Device for Fake {
    fn apply(&mut self, cmd: DevCmd) -> Result<(), String> {
        match cmd {
            DevCmd::Brightness(p) => self.brightness = p,
            DevCmd::Key(i, img) => {
                let path = self.dir.join(format!("key-{i:02}.png"));
                img.save(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            DevCmd::Lcd(img) => {
                let path = self.dir.join("lcd.png");
                img.save(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            DevCmd::Flush => {}
        }
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<RawInput>, String> {
        match self.inputs.recv_timeout(timeout) {
            Ok(first) => {
                let mut out = vec![first];
                while let Ok(more) = self.inputs.try_recv() {
                    out.push(more);
                }
                Ok(out)
            }
            Err(RecvTimeoutError::Timeout) => Ok(vec![]),
            // The test dropped its sender: keep the fake alive without input.
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(timeout);
                Ok(vec![])
            }
        }
    }
}

/// Enumerator with one fake deck. `open` hands out a [`Fake`] whose inputs come from the
/// sender returned by [`FakeEnumerator::new`].
pub struct FakeEnumerator {
    serial: String,
    kind: Kind,
    dir: PathBuf,
    inputs: Option<Receiver<RawInput>>,
    /// Cleared by a test to unplug the deck (scans stop finding it).
    present: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FakeEnumerator {
    /// A fake deck of `kind` named `serial`, rendering into `dir/<serial>/`.
    pub fn new(kind: Kind, serial: &str, dir: PathBuf) -> (FakeEnumerator, Sender<RawInput>) {
        let (tx, rx) = mpsc::channel();
        (
            FakeEnumerator {
                serial: serial.to_string(),
                kind,
                dir,
                inputs: Some(rx),
                present: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            },
            tx,
        )
    }

    /// Set to false to unplug the fake deck (the next scan no longer finds it), true to plug
    /// it back in.
    pub fn presence(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.present.clone()
    }

    /// Name of the fake model, for logs.
    pub fn model(&self) -> &'static str {
        kind_name(self.kind)
    }
}

impl Enumerator for FakeEnumerator {
    fn scan(&mut self) -> Vec<Found> {
        if !self.present.load(std::sync::atomic::Ordering::SeqCst) {
            return Vec::new();
        }
        vec![Found {
            serial: self.serial.clone(),
            kind: self.kind,
            availability: Availability::Available,
        }]
    }

    fn open(&mut self, serial: &str) -> Result<Box<dyn Device>, OpenError> {
        if serial != self.serial {
            return Err(OpenError::Other("no such fake device".into()));
        }
        let inputs = self.inputs.take().unwrap_or_else(|| mpsc::channel().1);
        let dir = self.dir.join(&self.serial);
        std::fs::create_dir_all(&dir).map_err(|e| OpenError::Other(e.to_string()))?;
        Ok(Box::new(Fake {
            dir,
            inputs,
            brightness: 0,
        }))
    }
}
