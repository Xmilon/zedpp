//! A small headless Chromium driven over the DevTools protocol: it streams the page as JPEG
//! frames (only when something changes) and takes mouse, wheel and key input, so a panel can
//! show a live, clickable page. One thread owns the browser process and its websocket; the
//! process dies with that thread, with the handle, and with Zed (PR_SET_PDEATHSIG).

use std::io::{BufRead as _, BufReader};
use std::net::TcpStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use base64::Engine as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

pub enum BrowserEvent {
    /// A new picture of the page, already in GPUI's BGRA layout. Call `ack_frame` with `ack`
    /// once it is shown; Chromium sends the next frame only after that.
    Frame { frame: image::Frame, ack: i64 },
    /// The page navigated (main frame).
    Url(String),
    /// The browser is gone; `Some` holds the reason when it failed.
    Closed(Option<String>),
}

enum Request {
    Command(String, Value),
    Stop,
}

pub struct BrowserHandle {
    requests: mpsc::Sender<Request>,
}

impl BrowserHandle {
    /// Starts Chromium in the background; events arrive on the returned receiver.
    pub fn start(width: u32, height: u32, scale: f32) -> (Self, UnboundedReceiver<BrowserEvent>) {
        let (requests, requests_rx) = mpsc::channel();
        let (events, events_rx) = unbounded();
        std::thread::Builder::new()
            .name("zedpp-browser".into())
            .spawn(move || {
                let result = run(&requests_rx, &events);
                events.unbounded_send(BrowserEvent::Closed(result.err().map(|error| format!("{error:#}")))).ok();
            })
            .expect("spawning a thread");
        let handle = Self { requests };
        handle.resize(width, height, scale);
        (handle, events_rx)
    }

    /// Sends a DevTools command to the page.
    pub fn command(&self, method: &str, params: Value) {
        self.requests.send(Request::Command(method.to_string(), params)).ok();
    }

    pub fn navigate(&self, url: &str) {
        self.command("Page.navigate", json!({ "url": url }));
    }

    pub fn ack_frame(&self, ack: i64) {
        self.command("Page.screencastFrameAck", json!({ "sessionId": ack }));
    }

    pub fn resize(&self, width: u32, height: u32, scale: f32) {
        let (width, height) = (width.max(50), height.max(50));
        self.command(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": false }),
        );
        self.command("Page.stopScreencast", json!({}));
        self.command(
            "Page.startScreencast",
            json!({
                "format": "jpeg",
                "quality": 80,
                "maxWidth": (width as f32 * scale) as u32,
                "maxHeight": (height as f32 * scale) as u32,
            }),
        );
    }

    /// Replaces the page's document with `html` while keeping its URL, so relative links still
    /// resolve. Scripts in it run, like on a reload.
    pub fn write_document(&self, html: &str) {
        let script = format!("document.open();document.write({});document.close();", Value::from(html));
        self.command("Runtime.evaluate", json!({ "expression": script }));
    }
}

impl Drop for BrowserHandle {
    fn drop(&mut self) {
        self.requests.send(Request::Stop).ok();
    }
}

pub fn find_browser() -> Option<PathBuf> {
    // The real binaries first: Arch's `chromium` script adds the desktop's flags (extensions,
    // Wayland, keyring) from chromium-flags.conf, which a hidden preview does not want.
    for binary in ["/usr/lib/chromium/chromium", "/opt/google/chrome/chrome"] {
        if Path::new(binary).is_file() {
            return Some(binary.into());
        }
    }
    // Brave's headless mode hangs on some setups, so it is the last resort.
    let path = std::env::var_os("PATH")?;
    ["chromium", "google-chrome-stable", "google-chrome", "brave"].iter().find_map(|name| {
        std::env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| candidate.is_file())
    })
}

struct Process(Child, PathBuf);

impl Drop for Process {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
        std::fs::remove_dir_all(&self.1).ok();
    }
}

fn launch() -> anyhow::Result<(Process, String)> {
    let browser = find_browser().context("the preview browser needs Chromium: sudo pacman -S chromium")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    // Profiles left behind when Zed exited without cleaning up (owner pid no longer alive).
    for entry in std::fs::read_dir(&runtime).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(pid) = name.strip_prefix("zedpp-browser-").and_then(|rest| rest.split('-').next())
            && !Path::new("/proc").join(pid).exists()
        {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
    // A throwaway profile, so it never touches your real browser profile.
    let profile = runtime.join(format!("zedpp-browser-{}-{:?}", std::process::id(), std::thread::current().id()));
    let mut command = Command::new(&browser);
    command
        .args([
            "--headless",
            "--disable-gpu",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-sync",
            "--mute-audio",
            "--hide-scrollbars",
            // Lightweight: one renderer, no separate GPU process, no per-site processes.
            "--in-process-gpu",
            "--renderer-process-limit=1",
            "--disable-site-isolation-trials",
            "--disable-features=Translate,OptimizationHints,MediaRouter,BackForwardCache,IsolateOrigins,site-per-process",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: prctl only sets a flag on the child; it allocates nothing.
    unsafe {
        command.pre_exec(|| {
            // Chromium dies with this thread (and so with Zed), never left running.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut child = command.spawn().with_context(|| format!("could not start {}", browser.display()))?;
    let stderr = child.stderr.take().expect("stderr is piped");
    let process = Process(child, profile);
    let (url_tx, url_rx) = mpsc::channel();
    // Keep reading stderr for the browser's whole life, or it blocks once the pipe is full.
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(url) = line.split_once("DevTools listening on ").map(|(_, url)| url.trim().to_string()) {
                url_tx.send(url).ok();
            }
        }
    });
    let url = url_rx
        .recv_timeout(Duration::from_secs(15))
        .map_err(|_| anyhow!("{} did not start its DevTools server", browser.display()))?;
    Ok((process, url))
}

struct Connection {
    socket: WebSocket<TcpStream>,
    next_id: i64,
}

impl Connection {
    fn open(url: &str) -> anyhow::Result<Self> {
        let address = url
            .strip_prefix("ws://")
            .and_then(|rest| rest.split('/').next())
            .with_context(|| format!("unexpected DevTools url {url}"))?;
        let stream = TcpStream::connect(address)?;
        let (socket, _) = tungstenite::client(url, stream).map_err(|error| anyhow!("DevTools handshake: {error}"))?;
        Ok(Self { socket, next_id: 1 })
    }

    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> anyhow::Result<i64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        self.socket.send(Message::text(message.to_string()))?;
        Ok(id)
    }

    /// Next message, or `None` after the read timeout.
    fn read(&mut self) -> anyhow::Result<Option<Value>> {
        match self.socket.read() {
            Ok(Message::Text(text)) => Ok(Some(serde_json::from_str(text.as_str())?)),
            Ok(Message::Close(_)) => bail!("the browser closed the connection"),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Sends a command and waits for its result (only used while starting up).
    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.send(session, method, params)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(message) = self.read()?
                && message["id"] == id
            {
                if let Some(error) = message.get("error") {
                    bail!("{method}: {error}");
                }
                return Ok(message["result"].clone());
            }
        }
        bail!("{method}: no answer from the browser")
    }
}

fn run(requests: &mpsc::Receiver<Request>, events: &UnboundedSender<BrowserEvent>) -> anyhow::Result<()> {
    let (_process, url) = launch()?;
    let mut connection = Connection::open(&url)?;
    connection.socket.get_mut().set_read_timeout(Some(Duration::from_millis(15)))?;
    let targets = connection.call(None, "Target.getTargets", json!({}))?;
    let page = targets["targetInfos"]
        .as_array()
        .and_then(|targets| targets.iter().find(|target| target["type"] == "page"))
        .and_then(|target| target["targetId"].as_str())
        .context("the browser has no page")?
        .to_string();
    let attached = connection.call(None, "Target.attachToTarget", json!({ "targetId": page, "flatten": true }))?;
    let session = attached["sessionId"].as_str().context("no DevTools session")?.to_string();
    connection.call(Some(&session), "Page.enable", json!({}))?;
    loop {
        loop {
            match requests.try_recv() {
                Ok(Request::Command(method, params)) => {
                    connection.send(Some(&session), &method, params)?;
                }
                Ok(Request::Stop) | Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        let Some(message) = connection.read()? else { continue };
        match message["method"].as_str() {
            Some("Page.screencastFrame") => {
                let params = &message["params"];
                let ack = params["sessionId"].as_i64().unwrap_or_default();
                let jpeg = base64::engine::general_purpose::STANDARD
                    .decode(params["data"].as_str().unwrap_or_default())
                    .context("frame data")?;
                let mut pixels = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
                    .context("frame decoding")?
                    .into_rgba8();
                for pixel in pixels.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                if events.unbounded_send(BrowserEvent::Frame { frame: image::Frame::new(pixels), ack }).is_err() {
                    return Ok(());
                }
            }
            Some("Page.frameNavigated") if message["params"]["frame"].get("parentId").is_none() => {
                if let Some(url) = message["params"]["frame"]["url"].as_str() {
                    events.unbounded_send(BrowserEvent::Url(url.to_string())).ok();
                }
            }
            _ => {}
        }
    }
}

/// DevTools key event fields for a GPUI keystroke: (key, code, windows key code, text).
pub fn key_fields(key: &str, key_char: Option<&str>) -> Option<(String, i64, Option<String>)> {
    let named = |name: &str, code: i64, text: Option<&str>| Some((name.to_string(), code, text.map(str::to_string)));
    match key {
        "enter" => named("Enter", 13, Some("\r")),
        "backspace" => named("Backspace", 8, None),
        "tab" => named("Tab", 9, None),
        "escape" => named("Escape", 27, None),
        "delete" => named("Delete", 46, None),
        "left" => named("ArrowLeft", 37, None),
        "up" => named("ArrowUp", 38, None),
        "right" => named("ArrowRight", 39, None),
        "down" => named("ArrowDown", 40, None),
        "home" => named("Home", 36, None),
        "end" => named("End", 35, None),
        "pageup" => named("PageUp", 33, None),
        "pagedown" => named("PageDown", 34, None),
        "space" => named(" ", 32, Some(" ")),
        _ => {
            let text = key_char?;
            let code = text.chars().next().map_or(0, |ch| ch.to_ascii_uppercase() as i64);
            Some((text.to_string(), code, Some(text.to_string())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_keys() {
        assert_eq!(key_fields("enter", None), Some(("Enter".into(), 13, Some("\r".into()))));
        assert_eq!(key_fields("a", Some("A")), Some(("A".into(), 65, Some("A".into()))));
        assert_eq!(key_fields("f13", None), None);
    }

    /// Starts a real Chromium, loads a red page, clicks a button that turns it blue.
    #[test]
    fn streams_frames_and_takes_clicks() {
        if find_browser().is_none() {
            eprintln!("no Chromium-family browser installed; skipping");
            return;
        }
        let (browser, mut events) = BrowserHandle::start(200, 100, 1.);
        browser.navigate(
            "data:text/html,<body style='margin:0;background:rgb(255,0,0)'>\
             <button style='width:200px;height:100px;opacity:0' \
             onclick=\"document.body.style.background='rgb(0,0,255)'\"></button></body>",
        );
        let mut wait_for = |want: [u8; 3]| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                match futures::executor::block_on(futures::StreamExt::next(&mut events)) {
                    Some(BrowserEvent::Frame { frame, ack }) => {
                        browser.ack_frame(ack);
                        let pixel = frame.buffer().get_pixel(100, 50).0;
                        // BGRA, JPEG is lossy.
                        let got = [pixel[2], pixel[1], pixel[0]];
                        if got.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 40) {
                            return true;
                        }
                    }
                    Some(BrowserEvent::Closed(error)) => panic!("browser closed: {error:?}"),
                    Some(BrowserEvent::Url(_)) => {}
                    None => return false,
                }
            }
            false
        };
        assert!(wait_for([255, 0, 0]), "never saw the red page");
        for kind in ["mousePressed", "mouseReleased"] {
            browser.command(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": 100, "y": 50, "button": "left", "clickCount": 1 }),
            );
        }
        assert!(wait_for([0, 0, 255]), "the click did not reach the page");
    }
}
