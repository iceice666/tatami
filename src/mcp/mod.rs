//! `tatami mcp`: the server that gives an AI agent its own screen, with a pointer and a keyboard.
//!
//! The agent starts this process, and sends one JSON value in each line on the standard input. This
//! is the Model Context Protocol (MCP) for local servers. The server knows the version without a
//! handshake, and the earlier versions with one. The basic tools have the names and the inputs of the
//! actions in the computer use tool of Claude.
//!
//! The screen opens when the agent uses the first tool. It closes when the agent closes the standard
//! input.

mod browser;
mod record;
mod tools;
mod tree;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use self::browser::Profile;
use self::record::Record;
use crate::action::launch;
use crate::apps;
use crate::compositor::AgentState;
use crate::compositor::remote::{
    AgentInput, AgentRequest, AgentScreen, AgentStatus, AgentWindow, Area, Button, Reply, Request,
    SOCKET_ENV, line,
};
use crate::config::{Config, cache_dir, state_dir};

/// The version in which each request has the version of the protocol.
const MODERN: &str = "2026-07-28";
/// The versions with a handshake. The last one is the newest.
const LEGACY: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";

const PARSE_ERROR: i32 = -32700;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const UNSUPPORTED_VERSION: i32 = -32022;

/// The apps need some time to draw the result of an action.
const DRAW_TIME: Duration = Duration::from_millis(400);
/// The time that `open_app` waits for the window.
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest time for one request while the user has the control. Then the agent must ask again,
/// because a client can stop to wait for an answer.
const USER_TIMEOUT: Duration = Duration::from_secs(300);

// These texts are for the agent.
const CLOSED: &str = "The screen closed, together with its apps. Maybe the user stopped it, so ask \
                      the user before you open a new one";
const USER_CONTROL: &str = "The user has the control of this screen now. Ask the user in the \
                            conversation when you can continue";
const SCREEN_CHANGED: &str = "The user used this screen, so it can be different now. This action did \
                              not happen. Take a screenshot first";

/// The time that the apps have to close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: f64 = 300.0;
/// The number of characters in one request. The pause after it gives the app time to read them.
const TEXT_PART: usize = 20;
const TEXT_PAUSE: Duration = Duration::from_millis(8);
const DRAG_STEPS: u32 = 12;
const DRAG_PAUSE: Duration = Duration::from_millis(12);

/// Every tool uses some of these values.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Arguments {
    coordinate: Option<(f64, f64)>,
    start_coordinate: Option<(f64, f64)>,
    region: Option<(f64, f64, f64, f64)>,
    text: Option<String>,
    duration: Option<f64>,
    repeat: Option<u32>,
    scroll_direction: Option<String>,
    scroll_amount: Option<u32>,
    app: Option<String>,
    command: Option<Vec<String>>,
    open: Vec<String>,
    directory: Option<PathBuf>,
    id: Option<u64>,
}

#[derive(Debug, PartialEq)]
enum Output {
    Text(String),
    /// A PNG file as Base64.
    Image(String),
}

/// The client does not want an answer to this request any more.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("the client cancelled the request")
    }
}

impl std::error::Error for Cancelled {}

struct Server {
    lines: Receiver<String>,
    /// The messages that came during a tool.
    waiting: VecDeque<Value>,
    /// The ID of the current request.
    request: Value,
    screen: Option<Screen>,
    last_input: Option<Instant>,
    /// How many times the user took the control, at the last time when the agent heard about it.
    user_turns: u64,
    /// The user did not finish the last request of the agent.
    asked: bool,
    asked_window: bool,
}

/// The connection to the compositor.
struct Screen {
    stream: BufReader<UnixStream>,
    /// The files of the browser, after the agent opened one.
    profile: Option<Profile>,
    /// The address of the D-Bus session bus of the apps.
    bus: Option<String>,
    record: Option<Record>,
}

pub fn run() -> Result<()> {
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut server = Server {
        lines,
        waiting: VecDeque::new(),
        request: Value::Null,
        screen: None,
        last_input: None,
        user_turns: 0,
        asked: false,
        asked_window: false,
    };
    while let Some(message) = server.next() {
        if let Some(answer) = server.answer(&message) {
            let mut output = std::io::stdout().lock();
            output.write_all(line(&answer)?.as_bytes())?;
            output.flush()?;
        }
    }
    if let Some(screen) = server.screen {
        screen.close();
    }
    Ok(())
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

impl Server {
    fn next(&mut self) -> Option<Value> {
        if let Some(message) = self.waiting.pop_front() {
            return Some(message);
        }
        loop {
            let line = self.lines.recv().ok()?;
            if !line.trim().is_empty() {
                return Some(read(&line));
            }
        }
    }

    fn answer(&mut self, message: &Value) -> Option<Value> {
        let Some(method) = message["method"].as_str() else {
            return Some(error(&Value::Null, PARSE_ERROR, "This is not a request"));
        };
        // A message without an ID is a notification, which has no answer.
        let id = message.get("id")?;
        let params = &message["params"];
        let version = params["_meta"][VERSION_KEY].as_str();
        if let Some(version) = version
            && version != MODERN
        {
            let mut answer = error(id, UNSUPPORTED_VERSION, "Unsupported protocol version");
            answer["error"]["data"] = json!({ "supported": [MODERN], "requested": version });
            return Some(answer);
        }
        let mut result = match method {
            "initialize" => {
                let wanted = params["protocolVersion"].as_str();
                let version = wanted.filter(|version| LEGACY.contains(version));
                json!({
                    "protocolVersion": version.unwrap_or(LEGACY[LEGACY.len() - 1]),
                    "capabilities": { "tools": {} },
                    "serverInfo": info(),
                    "instructions": tools::INSTRUCTIONS,
                })
            }
            "server/discover" => json!({
                "supportedVersions": [MODERN],
                "capabilities": { "tools": {} },
                "instructions": tools::INSTRUCTIONS,
                "ttlMs": 0,
                "cacheScope": "private",
            }),
            "ping" => json!({}),
            "tools/list" => {
                let mut result = json!({ "tools": tools::list() });
                if version.is_some() {
                    result["ttlMs"] = json!(0);
                    result["cacheScope"] = json!("private");
                }
                result
            }
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                if !tools::exists(name) {
                    let message = format!("There is no tool \"{name}\"");
                    return Some(error(id, INVALID_PARAMS, &message));
                }
                self.request = id.clone();
                match self.call_and_record(name, &params["arguments"]) {
                    Ok(output) => json!({ "content": [content(output)], "isError": false }),
                    Err(problem) if problem.is::<Cancelled>() => return None,
                    Err(problem) => {
                        let output = Output::Text(format!("Error: {problem:#}"));
                        json!({ "content": [content(output)], "isError": true })
                    }
                }
            }
            _ => {
                let message = format!("There is no method \"{method}\"");
                return Some(error(id, METHOD_NOT_FOUND, &message));
            }
        };
        if version.is_some() || method == "server/discover" {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({ SERVER_KEY: info() });
        }
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// Waits. The client can cancel the request in this time.
    fn pause(&mut self, time: Duration) -> Result<()> {
        let end = Instant::now() + time;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let message = read(&line);
                    let is_cancel = message["method"] == "notifications/cancelled";
                    if is_cancel && message["params"]["requestId"] == self.request {
                        return Err(Cancelled.into());
                    }
                    self.waiting.push_back(message);
                }
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                // The client is gone.
                Err(RecvTimeoutError::Disconnected) => return Err(Cancelled.into()),
            }
        }
    }

    fn ask<T: DeserializeOwned>(&mut self, request: &AgentRequest) -> Result<T> {
        if self.screen.is_none() {
            self.screen = Some(Screen::open()?);
        }
        let screen = self.screen.as_mut().context("there is no screen")?;
        match screen.ask::<Reply<T>>(request) {
            Ok(reply) => reply.map_err(|message| anyhow!(message)),
            Err(error) => {
                self.screen = None;
                self.user_turns = 0;
                self.asked = false;
                self.asked_window = false;
                Err(error.context(CLOSED))
            }
        }
    }

    fn input(&mut self, input: AgentInput) -> Result<()> {
        self.ask::<()>(&AgentRequest::Input(input))?;
        self.last_input = Some(Instant::now());
        Ok(())
    }

    /// Waits until the user gives the control back.
    fn wait_for_user(&mut self) -> Result<Option<AgentStatus>> {
        let end = Instant::now() + USER_TIMEOUT;
        while Instant::now() < end {
            let status: AgentStatus = self.ask(&AgentRequest::Status)?;
            if status.state == AgentState::Running {
                return Ok(Some(status));
            }
            self.pause(Duration::from_millis(250))?;
        }
        Ok(None)
    }

    /// Waits until the agent has the control. After the user had it, an action could have the wrong
    /// effect, so only pictures and lists are possible at first.
    fn prepare(&mut self, only_looks: bool) -> Result<()> {
        let status = self.wait_for_user()?.context(USER_CONTROL)?;
        let old = std::mem::replace(&mut self.user_turns, status.user_turns);
        ensure!(only_looks || old == status.user_turns, SCREEN_CHANGED);
        Ok(())
    }

    /// The user selects the window, or refuses. The agent cannot use the window.
    fn see_user_window(&mut self, text: &str) -> Result<Output> {
        // The agent can ask again while the first question is still open.
        if !self.asked_window {
            self.wait_for_user()?.context(USER_CONTROL)?;
            self.ask::<()>(&AgentRequest::AskWindow(text.to_owned()))?;
            self.asked_window = true;
        }
        match self.wait_for_user() {
            Ok(Some(_)) => {
                self.asked_window = false;
                let picture: Option<String> = self.ask(&AgentRequest::TakeWindow)?;
                Ok(picture.map_or_else(
                    || Output::Text("The user refused to show a window.".into()),
                    Output::Image,
                ))
            }
            Ok(None) => {
                let answer = "The user did not answer yet. Use see_user_window again to wait.";
                Ok(Output::Text(answer.into()))
            }
            Err(error) => {
                self.stop_to_ask()?;
                Err(error)
            }
        }
    }

    fn stop_to_ask(&mut self) -> Result<()> {
        if self.screen.is_some() {
            self.ask::<()>(&AgentRequest::AskUser(None))?;
        }
        self.asked = false;
        self.asked_window = false;
        Ok(())
    }

    fn ask_user(&mut self, text: &str) -> Result<Output> {
        // The user can be ready before the agent asks again.
        let is_ready = |status: &AgentStatus| status.state == AgentState::Running;
        if !self.asked || !is_ready(&self.ask(&AgentRequest::Status)?) {
            self.ask::<()>(&AgentRequest::AskUser(Some(text.to_owned())))?;
            self.asked = true;
        }
        match self.wait_for_user() {
            Ok(Some(status)) => {
                self.asked = false;
                self.user_turns = status.user_turns;
                let answer = "The user is ready, and gave the control back. Take a screenshot.";
                Ok(Output::Text(answer.into()))
            }
            Ok(None) => {
                let answer = "The user is not ready yet. Use ask_user again to continue to wait.";
                Ok(Output::Text(answer.into()))
            }
            Err(error) => {
                self.stop_to_ask()?;
                Err(error)
            }
        }
    }

    fn move_to(&mut self, position: Option<(f64, f64)>) -> Result<()> {
        match position {
            Some((x, y)) => self.input(AgentInput::Move { x, y }),
            None => Ok(()),
        }
    }

    fn button(&mut self, button: Button, pressed: bool) -> Result<()> {
        self.input(AgentInput::Button { button, pressed })
    }

    /// Holds the keys down during this work.
    fn with_keys(
        &mut self,
        keys: Option<&str>,
        work: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let names = keys.map(key_names).unwrap_or_default();
        if names.is_empty() {
            return work(self);
        }
        let keys = |names, pressed| AgentInput::Keys { names, pressed };
        self.input(keys(names.clone(), true))?;
        let result = work(self);
        self.input(keys(names, false))?;
        result
    }

    /// The record shows what the agent did, and the screen before each action.
    fn call_and_record(&mut self, name: &str, arguments: &Value) -> Result<Output> {
        let mut before = None;
        let result = self.call(name, arguments, &mut before);
        let text = match &result {
            Ok(Output::Text(text)) => text.clone(),
            Ok(Output::Image(_)) => "A picture".into(),
            Err(error) => format!("Error: {error:#}"),
        };
        let picture = match &result {
            Ok(Output::Image(picture)) => Some(&**picture),
            _ => before.as_deref(),
        };
        let screen = self.screen.as_mut();
        if let Some(record) = screen.and_then(|screen| screen.record.as_mut())
            && let Err(error) = record.add(name, arguments, &text, picture)
        {
            tracing::warn!("cannot record an action: {error:#}");
        }
        result
    }

    /// `before` gets a picture of the screen before the action.
    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        before: &mut Option<String>,
    ) -> Result<Output> {
        let arguments = match arguments {
            Value::Null => Arguments::default(),
            value => Arguments::deserialize(value).context("The input is not correct")?,
        };
        let position = arguments.coordinate;
        let keys = arguments.text.as_deref();
        let text = arguments
            .text
            .as_deref()
            .context("The input \"text\" is missing");
        let click = |button, count| (button, count);
        match name {
            "ask_user" => return self.ask_user(text?),
            "see_user_window" => return self.see_user_window(text?),
            "wait" => {}
            _ => {
                let looks = [
                    "screenshot",
                    "zoom",
                    "list_windows",
                    "cursor_position",
                    "read_tree",
                ];
                let only_looks = looks.contains(&name);
                self.prepare(only_looks)?;
                if !only_looks {
                    *before = Some(self.ask(&AgentRequest::Screenshot { area: None })?);
                }
            }
        }
        let (button, count) = match name {
            "screenshot" => return self.screenshot(None),
            "zoom" => {
                let region = arguments
                    .region
                    .context("The input \"region\" is missing")?;
                let (left, top, right, bottom) = region;
                return self.screenshot(Some(Area {
                    x: left,
                    y: top,
                    width: right - left,
                    height: bottom - top,
                }));
            }
            "cursor_position" => {
                let (x, y): (f64, f64) = self.ask(&AgentRequest::Pointer)?;
                return Ok(Output::Text(format!("X={x:.0}, Y={y:.0}")));
            }
            "list_windows" => {
                let windows: Vec<AgentWindow> = self.ask(&AgentRequest::Windows)?;
                return Ok(Output::Text(describe(&windows)));
            }
            "read_tree" => {
                self.wait_for_drawing()?;
                let windows: Vec<AgentWindow> = self.ask(&AgentRequest::Windows)?;
                let bus = self.screen.as_ref().and_then(|screen| screen.bus.clone());
                let bus = bus.context("The apps have no session bus")?;
                let tree = tree::read(&bus, &windows, keys);
                return runtime()?.block_on(tree).map(Output::Text);
            }
            "focus_window" => {
                let id = arguments.id.context("The input \"id\" is missing")?;
                self.ask::<()>(&AgentRequest::Focus(id))?;
                self.last_input = Some(Instant::now());
                return Ok(done());
            }
            "open_app" => return self.open_app(&arguments),
            "left_click" => click(Button::Left, 1),
            "right_click" => click(Button::Right, 1),
            "middle_click" => click(Button::Middle, 1),
            "double_click" => click(Button::Left, 2),
            "triple_click" => click(Button::Left, 3),
            "mouse_move" => {
                self.move_to(Some(
                    position.context("The input \"coordinate\" is missing")?,
                ))?;
                return Ok(done());
            }
            "left_mouse_down" | "left_mouse_up" => {
                self.button(Button::Left, name == "left_mouse_down")?;
                return Ok(done());
            }
            "left_click_drag" => {
                let start = arguments.start_coordinate;
                let start = start.context("The input \"start_coordinate\" is missing")?;
                let end = position.context("The input \"coordinate\" is missing")?;
                self.with_keys(keys, |server| server.drag(start, end))?;
                return Ok(done());
            }
            "scroll" => {
                let direction = arguments.scroll_direction.as_deref();
                let (x, y) = match direction {
                    Some("up") => (0.0, -1.0),
                    Some("down") => (0.0, 1.0),
                    Some("left") => (-1.0, 0.0),
                    Some("right") => (1.0, 0.0),
                    _ => bail!("The input \"scroll_direction\" must be up, down, left, or right"),
                };
                let steps = arguments.scroll_amount.unwrap_or(3);
                ensure!(
                    steps <= 100,
                    "The input \"scroll_amount\" must be 100 or less"
                );
                self.move_to(position)?;
                self.with_keys(keys, |server| {
                    for _ in 0..steps {
                        server.input(AgentInput::Scroll { x, y })?;
                    }
                    Ok(())
                })?;
                return Ok(done());
            }
            "type" => {
                let text = text?.replace("\r\n", "\n");
                let characters: Vec<char> = text.chars().collect();
                for part in characters.chunks(TEXT_PART) {
                    self.input(AgentInput::Text(part.iter().collect()))?;
                    self.pause(TEXT_PAUSE)?;
                }
                return Ok(done());
            }
            "key" => {
                let repeat = arguments.repeat.unwrap_or(1);
                ensure!(
                    (1..=100).contains(&repeat),
                    "The input \"repeat\" must be from 1 to 100"
                );
                let text = text?;
                for _ in 0..repeat {
                    self.with_keys(Some(text), |_| Ok(()))?;
                }
                return Ok(done());
            }
            "hold_key" => {
                let time = duration(&arguments)?;
                self.with_keys(Some(text?), |server| server.pause(time))?;
                return Ok(done());
            }
            "wait" => {
                self.pause(duration(&arguments)?)?;
                return Ok(done());
            }
            _ => bail!("There is no tool \"{name}\""),
        };
        self.move_to(position)?;
        self.with_keys(keys, |server| {
            for _ in 0..count {
                server.button(button, true)?;
                server.button(button, false)?;
            }
            Ok(())
        })?;
        Ok(done())
    }

    fn drag(&mut self, start: (f64, f64), end: (f64, f64)) -> Result<()> {
        self.move_to(Some(start))?;
        self.button(Button::Left, true)?;
        let mut work = || {
            for step in 1..=DRAG_STEPS {
                self.pause(DRAG_PAUSE)?;
                let part = f64::from(step) / f64::from(DRAG_STEPS);
                let x = start.0 + (end.0 - start.0) * part;
                let y = start.1 + (end.1 - start.1) * part;
                self.move_to(Some((x, y)))?;
            }
            // The app that gets the data must first answer the last movement.
            self.pause(DRAG_PAUSE * 4)
        };
        let result = work();
        self.button(Button::Left, false)?;
        result
    }

    fn screenshot(&mut self, area: Option<Area>) -> Result<Output> {
        self.wait_for_drawing()?;
        self.ask(&AgentRequest::Screenshot { area })
            .map(Output::Image)
    }

    fn wait_for_drawing(&mut self) -> Result<()> {
        match self.last_input.take() {
            Some(time) => self.pause(DRAW_TIME.saturating_sub(time.elapsed())),
            None => Ok(()),
        }
    }

    fn open_app(&mut self, arguments: &Arguments) -> Result<Output> {
        let before: Vec<AgentWindow> = self.ask(&AgentRequest::Windows)?;
        let runtime = runtime()?;
        let directory = match &arguments.directory {
            Some(directory) => directory
                .canonicalize()
                .context("The directory does not exist")?,
            None => std::env::current_dir()?,
        };
        let command = match (&arguments.app, &arguments.command) {
            (Some(app), None) => {
                let entry = apps::search(app)?;
                let home = std::env::home_dir().context("There is no home directory")?;
                let is_dev_tool = Config::load(&home)
                    .dev_tools
                    .contains(&entry.id().to_owned());
                // The user can also ask for a directory for a different app.
                let uses_directory = is_dev_tool || arguments.directory.is_some();
                let directory = uses_directory.then_some(&*directory);
                let open: Vec<&str> = arguments.open.iter().map(|one| &**one).collect();
                let mut command = runtime.block_on(launch::command(&entry, directory, &open))?;
                if browser::is_browser(&entry) {
                    let screen = self.screen.as_mut().context("there is no screen")?;
                    let profile = match &mut screen.profile {
                        Some(profile) => profile,
                        none => none.insert(Profile::new(&cache_dir(&home))?),
                    };
                    command.extend(profile.options(&entry)?);
                }
                command
            }
            (None, Some(command)) => {
                ensure!(!command.is_empty(), "The input \"command\" is empty");
                let mut all = runtime.block_on(launch::in_directory(&directory))?;
                all.extend(command.iter().cloned());
                all
            }
            _ => bail!("Give \"app\" or \"command\", and not both"),
        };
        self.ask::<()>(&AgentRequest::Spawn {
            command,
            directory: None,
        })?;
        let end = Instant::now() + OPEN_TIMEOUT;
        while Instant::now() < end {
            self.pause(Duration::from_millis(100))?;
            let windows: Vec<AgentWindow> = self.ask(&AgentRequest::Windows)?;
            if windows.len() > before.len() {
                self.last_input = Some(Instant::now());
                return Ok(Output::Text(describe(&windows)));
            }
        }
        let seconds = OPEN_TIMEOUT.as_secs();
        Ok(Output::Text(format!(
            "The program started, but it opened no window in {seconds} seconds. If the \
             user already uses this app, the window can be on the screen of the user."
        )))
    }
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build()
}

fn read(line: &str) -> Value {
    serde_json::from_str(line).unwrap_or_default()
}

fn info() -> Value {
    json!({ "name": "tatami", "version": env!("CARGO_PKG_VERSION") })
}

fn content(output: Output) -> Value {
    match output {
        Output::Text(text) => json!({ "type": "text", "text": text }),
        Output::Image(data) => json!({ "type": "image", "data": data, "mimeType": "image/png" }),
    }
}

fn done() -> Output {
    Output::Text("Done".into())
}

fn duration(arguments: &Arguments) -> Result<Duration> {
    let seconds = arguments
        .duration
        .context("The input \"duration\" is missing")?;
    let is_valid = (0.0..=LONGEST_WAIT).contains(&seconds);
    ensure!(
        is_valid,
        "The input \"duration\" must be from 0 to {LONGEST_WAIT}"
    );
    Ok(Duration::from_secs_f64(seconds))
}

/// The names that XKB uses for a combination like `ctrl+s`.
fn key_names(keys: &str) -> Vec<String> {
    let keys = keys.trim();
    // `+` alone, or at the end, is the key itself.
    let (keys, plus) = match keys.strip_suffix('+') {
        Some(rest) => (rest.strip_suffix('+').unwrap_or(rest), Some("plus")),
        None => (keys, None),
    };
    let names = keys
        .split('+')
        .map(str::trim)
        .filter(|name| !name.is_empty());
    names.chain(plus).map(key_name).collect()
}

fn key_name(name: &str) -> String {
    let known = match &*name.to_ascii_lowercase() {
        "ctrl" | "control" => "Control_L",
        "shift" => "Shift_L",
        "alt" | "option" => "Alt_L",
        "super" | "cmd" | "command" | "win" | "windows" | "meta" => "Super_L",
        "return" | "enter" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "pageup" | "page_up" | "prior" => "Page_Up",
        "pagedown" | "page_down" | "next" => "Page_Down",
        _ => return symbol_name(name),
    };
    known.to_owned()
}

/// The name for a character like `/`, or the same name.
fn symbol_name(name: &str) -> String {
    use smithay::input::keyboard::xkb;
    let mut characters = name.chars();
    match (characters.next(), characters.next()) {
        (Some(one), None) => xkb::keysym_get_name(xkb::utf32_to_keysym(one as u32)),
        _ => {
            // Function keys can come as `f5`.
            let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
            let exact = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
            let no_symbol = xkb::Keysym::NoSymbol;
            if exact == no_symbol && symbol != no_symbol {
                xkb::keysym_get_name(symbol)
            } else {
                name.to_owned()
            }
        }
    }
}

fn describe(windows: &[AgentWindow]) -> String {
    if windows.is_empty() {
        return "There are no windows.".into();
    }
    let window = |window: &AgentWindow| {
        let title = window.title.as_deref().unwrap_or("(no title)");
        let app = window.app_id.as_deref().unwrap_or("unknown app");
        let area = window.area.map_or_else(
            || "behind other windows".into(),
            |Area {
                 x,
                 y,
                 width,
                 height,
             }| {
                let (right, bottom) = (x + width, y + height);
                format!("from [{x:.0}, {y:.0}] to [{right:.0}, {bottom:.0}]")
            },
        );
        let id = window.id;
        let focus = if window.focused {
            ", has the focus"
        } else {
            ""
        };
        format!("- ID {id}: \"{title}\" ({app}), {area}{focus}")
    };
    let lines: Vec<String> = windows.iter().map(window).collect();
    lines.join("\n")
}

impl Screen {
    fn open() -> Result<Self> {
        let socket = std::env::var_os(SOCKET_ENV).filter(|path| !path.is_empty());
        let socket = socket.with_context(|| {
            format!("Tatami is not the compositor here: {SOCKET_ENV} is not set")
        })?;
        let stream = UnixStream::connect(socket).context("cannot connect to the compositor")?;
        let directory = std::env::current_dir().unwrap_or_default();
        let request = Request::Agent {
            name: workspace_name(&directory),
        };
        let mut screen = Self {
            stream: BufReader::new(stream),
            profile: None,
            bus: None,
            record: None,
        };
        let reply: Reply<AgentScreen> = screen.ask(&request)?;
        let info = reply.map_err(|message| anyhow!(message))?;
        tracing::debug!("the screen is on {}", info.socket);
        screen.bus = info.bus;
        let home = std::env::home_dir().context("There is no home directory")?;
        let record = Record::new(&state_dir(&home), &workspace_name(&directory));
        screen.record = record
            .inspect_err(|error| tracing::warn!("cannot record the actions: {error:#}"))
            .ok();
        Ok(screen)
    }

    fn ask<T: DeserializeOwned>(&mut self, request: &impl serde::Serialize) -> Result<T> {
        self.stream.get_mut().write_all(line(request)?.as_bytes())?;
        let mut line = String::new();
        self.stream.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }

    /// Waits until the apps are closed, and then removes the files of the browser.
    fn close(mut self) {
        let stream = self.stream.get_ref();
        let _ = stream.shutdown(Shutdown::Write);
        let _ = stream.set_read_timeout(Some(CLOSE_TIMEOUT));
        let _ = self.stream.read_to_end(&mut Vec::new());
    }
}

fn workspace_name(directory: &Path) -> String {
    match directory.file_name() {
        Some(name) => format!("agent · {}", name.to_string_lossy()),
        None => "agent".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> (mpsc::Sender<String>, Server) {
        let (sender, lines) = mpsc::channel();
        let server = Server {
            lines,
            waiting: VecDeque::new(),
            request: Value::Null,
            screen: None,
            last_input: None,
            user_turns: 0,
            asked: false,
            asked_window: false,
        };
        (sender, server)
    }

    #[test]
    fn a_client_can_use_the_handshake() {
        let (_sender, mut server) = server();
        let mut ask = |version: &str| {
            let params = json!({ "protocolVersion": version });
            let request = json!({ "id": 1, "method": "initialize", "params": params });
            server.answer(&request).unwrap()["result"]["protocolVersion"].clone()
        };
        assert_eq!(ask("2025-06-18"), "2025-06-18");
        assert_eq!(ask("2099-01-01"), "2025-11-25");
        let ready = json!({ "method": "notifications/initialized" });
        assert_eq!(server.answer(&ready), None);
        let tools = server
            .answer(&json!({ "id": 2, "method": "tools/list" }))
            .unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 23);
        assert!(tools["result"].get("resultType").is_none());
    }

    #[test]
    fn a_client_can_send_the_version_with_each_request() {
        let (_sender, mut server) = server();
        let mut ask = |method: &str, version: &str| {
            let params = json!({ "_meta": { VERSION_KEY: version } });
            let request = json!({ "id": "a", "method": method, "params": params });
            server.answer(&request).unwrap()
        };
        let answer = ask("server/discover", MODERN);
        assert_eq!(answer["result"]["supportedVersions"], json!([MODERN]));
        assert_eq!(answer["result"]["resultType"], "complete");
        assert_eq!(answer["result"]["_meta"][SERVER_KEY]["name"], "tatami");
        assert_eq!(
            ask("tools/list", MODERN)["result"]["resultType"],
            "complete"
        );
        let answer = ask("tools/list", "1900-01-01");
        assert_eq!(answer["error"]["code"], UNSUPPORTED_VERSION);
        assert_eq!(answer["error"]["data"]["supported"], json!([MODERN]));
    }

    #[test]
    fn errors_have_an_answer() {
        let (_sender, mut server) = server();
        let mut ask = |request: Value| server.answer(&request).unwrap();
        assert_eq!(ask(Value::Null)["error"]["code"], PARSE_ERROR);
        let unknown = ask(json!({ "id": 1, "method": "resources/list" }));
        assert_eq!(unknown["error"]["code"], METHOD_NOT_FOUND);
        let mut call = |name: &str, arguments: Value| {
            let params = json!({ "name": name, "arguments": arguments });
            ask(json!({ "id": 1, "method": "tools/call", "params": params }))
        };
        assert_eq!(call("fly", json!({}))["error"]["code"], INVALID_PARAMS);
        let result = call("wait", json!({ "duration": 301 }))["result"].clone();
        assert_eq!(result["isError"], true);
        let result = call("wait", json!({ "time": 1 }))["result"].clone();
        assert_eq!(result["isError"], true);
        let result = call("wait", json!({ "duration": 0 }))["result"].clone();
        assert_eq!(result["content"][0]["text"], "Done");
    }

    #[test]
    fn a_client_can_cancel_a_long_action() {
        let (sender, mut server) = server();
        let other = json!({ "id": 8, "method": "ping" });
        sender.send(other.to_string()).unwrap();
        let params = json!({ "requestId": 7 });
        let cancel = json!({ "method": "notifications/cancelled", "params": params });
        sender.send(cancel.to_string()).unwrap();
        let params = json!({ "name": "wait", "arguments": { "duration": 200 } });
        let request = json!({ "id": 7, "method": "tools/call", "params": params });
        assert_eq!(server.answer(&request), None);
        // The other request still gets its answer.
        assert_eq!(server.next(), Some(other));
    }

    #[test]
    fn the_names_of_keys_are_the_names_of_xkb() {
        let names = |keys: &str| key_names(keys).join(" ");
        assert_eq!(names("ctrl+s"), "Control_L s");
        assert_eq!(names("ctrl+shift+T"), "Control_L Shift_L T");
        assert_eq!(names("Return"), "Return");
        assert_eq!(names("alt+f4"), "Alt_L F4");
        assert_eq!(names("ctrl+/"), "Control_L slash");
        assert_eq!(names("ctrl++"), "Control_L plus");
        assert_eq!(names("+"), "plus");
        assert_eq!(names("Page_Down"), "Page_Down");
        assert_eq!(names("XF86AudioPlay"), "XF86AudioPlay");
        assert_eq!(names("nothing"), "nothing");
    }

    #[test]
    fn the_workspace_has_the_name_of_the_directory() {
        assert_eq!(
            workspace_name(Path::new("/home/me/code/golem")),
            "agent · golem"
        );
        assert_eq!(workspace_name(Path::new("/")), "agent");
    }
}
