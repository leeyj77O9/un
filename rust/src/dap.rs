//! Minimal Debug Adapter Protocol server over stdio — bytecode-only phase 1.
//!
//! This is an **opt-in** CLI (`un dap`) and does not change any default
//! execution path. The adapter accepts DAP's `Content-Length` framed JSON
//! messages, launches scripts through the ordinary `un run` entry point as a
//! child process, and forwards its stdout/stderr as `output` events.
//!
//! Phase 1 deliberately stops short of debugger-grade control: the VM has no
//! pause/step hooks and there are no native debug symbols, so requests that
//! would need a suspended debuggee (`stackTrace`, `scopes`, `variables`,
//! stepping, `evaluate`, …) answer with an explicit `unsupported` failure
//! instead of returning fabricated empty results. Breakpoints are **verified
//! against the `.unbc` source map** (source line -> instruction span) and are
//! never "hit": they are a static mapping check only.

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use unvm::json::write_json_string;
use unvm::source::Source;

const UNSUPPORTED_ID: i64 = 2001;
const DRAIN_MS: u64 = 300;

// ---- JSON (small self-contained reader/writer, same wire format as LSP) ---

#[derive(Clone, Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn obj(pairs: Vec<(&str, Json)>) -> Json {
        Json::Obj(
            pairs
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(number) => Some(*number),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Json {
        Json::Str(value.to_string())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Json {
        Json::Str(value)
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Json {
        Json::Bool(value)
    }
}

struct JsonReader<'a> {
    chars: &'a [char],
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.peek() {
            Some(ch) if ch == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!("expected '{expected}', found {other:?}")),
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => Ok(Json::Str(self.string()?)),
            Some('t') => self.literal("true", Json::Bool(true)),
            Some('f') => self.literal("false", Json::Bool(false)),
            Some('n') => self.literal("null", Json::Null),
            Some(ch) if ch == '-' || ch.is_ascii_digit() => self.number(),
            other => Err(format!("unexpected token {other:?}")),
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect('{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Json::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(':')?;
            let value = self.value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some('}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                other => return Err(format!("expected ',' or '}}', found {other:?}")),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect('[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                other => return Err(format!("expected ',' or ']', found {other:?}")),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let ch = *self.chars.get(self.pos).ok_or("unterminated string")?;
            self.pos += 1;
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let escape = *self.chars.get(self.pos).ok_or("unterminated escape")?;
                    self.pos += 1;
                    match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let high = self.hex4()?;
                            let code_point = if (0xD800..0xDC00).contains(&high) {
                                self.expect('\\')?;
                                self.expect('u')?;
                                let low = self.hex4()?;
                                0x10000 + (((high - 0xD800) << 10) | (low - 0xDC00))
                            } else {
                                high
                            };
                            out.push(char::from_u32(code_point).ok_or("invalid unicode scalar")?);
                        }
                        other => return Err(format!("invalid escape '\\{other}'")),
                    }
                }
                _ => out.push(ch),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let ch = *self.chars.get(self.pos).ok_or("unterminated \\u escape")?;
            self.pos += 1;
            value = value * 16
                + ch.to_digit(16)
                    .ok_or("invalid hex digit in \\u escape")?;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while matches!(
            self.peek(),
            Some(ch) if ch.is_ascii_digit() || matches!(ch, '-' | '+' | '.' | 'e' | 'E')
        ) {
            self.pos += 1;
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse::<f64>().map(Json::Num).map_err(|_| "invalid number".to_string())
    }

    fn literal(&mut self, text: &str, value: Json) -> Result<Json, String> {
        for expected in text.chars() {
            self.expect(expected)?;
        }
        Ok(value)
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut reader = JsonReader { chars: &chars, pos: 0 };
    let value = reader.value()?;
    reader.skip_ws();
    if reader.pos != chars.len() {
        return Err("trailing data after JSON value".to_string());
    }
    Ok(value)
}

fn write_json_value(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Num(number) => {
            if number.fract() == 0.0 && number.abs() < 1e15 {
                out.push_str(&format!("{}", *number as i64));
            } else {
                out.push_str(&number.to_string());
            }
        }
        Json::Str(text) => write_json_string(text, out),
        Json::Arr(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_value(item, out);
            }
            out.push(']');
        }
        Json::Obj(entries) => {
            out.push('{');
            for (index, (key, value)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(key, out);
                out.push(':');
                write_json_value(value, out);
            }
            out.push('}');
        }
    }
}

fn to_json(value: &Json) -> String {
    let mut out = String::new();
    write_json_value(value, &mut out);
    out
}

// ---- Content-Length framing ------------------------------------------------

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn content_length(header: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(header).ok()?;
    for line in text.split("\r\n") {
        let mut parts = line.splitn(2, ':');
        let name = parts.next()?.trim().to_ascii_lowercase();
        if name == "content-length" {
            return parts.next()?.trim().parse::<usize>().ok();
        }
    }
    None
}

fn take_message(buffer: &mut Vec<u8>) -> Option<String> {
    let header_end = find_header_end(buffer)?;
    let length = content_length(&buffer[..header_end])?;
    let total = header_end + 4 + length;
    if buffer.len() < total {
        return None;
    }
    let body = buffer[header_end + 4..total].to_vec();
    buffer.drain(..total);
    Some(String::from_utf8_lossy(&body).into_owned())
}

// ---- Debuggee supervision --------------------------------------------------

enum AdapterEvent {
    Message(String),
    InputClosed,
    Output { category: &'static str, text: String },
    DebuggeeExited { code: Option<i32> },
}

fn forward_output<R: Read>(stream: Option<R>, category: &'static str, tx: Sender<AdapterEvent>) {
    let Some(stream) = stream else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        match line {
            Ok(text) => {
                let _ = tx.send(AdapterEvent::Output {
                    category,
                    text: format!("{text}\n"),
                });
            }
            Err(_) => break,
        }
    }
}

/// Owns the child for its whole lifetime. A `()` on `kill_rx` requests a
/// terminate (used by `disconnect`); exit is then reported to the protocol
/// loop so it can emit `terminated` / `exited` before shutting down.
fn monitor_child(mut child: Child, kill_rx: Receiver<()>, tx: Sender<AdapterEvent>) {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_tx = tx.clone();
    let out_thread = thread::spawn(move || forward_output(stdout, "stdout", out_tx));
    let err_tx = tx.clone();
    let err_thread = thread::spawn(move || forward_output(stderr, "stderr", err_tx));

    loop {
        match kill_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(()) => {
                let _ = child.kill();
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => thread::sleep(Duration::from_millis(5)),
        }
        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            break;
        }
    }
    let _ = out_thread.join();
    let _ = err_thread.join();
    let code = child
        .wait()
        .ok()
        .and_then(|status| status.code());
    let _ = tx.send(AdapterEvent::DebuggeeExited { code });
}

// ---- Source-map verification -----------------------------------------------

struct ImageInfo {
    /// 1-based source lines that own at least one `.unbc` instruction span.
    mapped_lines: BTreeSet<usize>,
}

fn load_image(path: &str) -> Result<ImageInfo, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {path}: {error}"))?;
    let source = Source::new(path, &text);
    let program = unvm::runner::compile_source(&source)
        .map_err(|error| format!("cannot compile {path}: {}", error.message()))?;
    let mut mapped_lines = BTreeSet::new();
    for proto in &program.protos {
        for &(start, _length) in &proto.source_map {
            mapped_lines.insert(source.get_line(start));
        }
    }
    Ok(ImageInfo { mapped_lines })
}

// ---- Server ----------------------------------------------------------------

struct Server {
    out: io::Stdout,
    events: Sender<AdapterEvent>,
    seq: i64,
    next_breakpoint: i64,
    program: Option<String>,
    image: Option<ImageInfo>,
    kill_tx: Option<Sender<()>>,
    child_ended: bool,
    exited_emitted: bool,
    done: bool,
}

impl Server {
    fn new(events: Sender<AdapterEvent>) -> Server {
        Server {
            out: io::stdout(),
            events,
            seq: 0,
            next_breakpoint: 1,
            program: None,
            image: None,
            kill_tx: None,
            child_ended: false,
            exited_emitted: false,
            done: false,
        }
    }

    fn next_seq(&mut self) -> i64 {
        let seq = self.seq;
        self.seq += 1;
        seq
    }

    fn write_message(&mut self, message: &Json) {
        let body = to_json(message);
        // DAP Content-Length counts bytes, not characters.
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = self.out.write_all(frame.as_bytes());
        let _ = self.out.flush();
    }

    fn respond_command(
        &mut self,
        request_seq: i64,
        command: &str,
        success: bool,
        body: Json,
        message: Option<&str>,
    ) {
        let mut pairs = vec![
            ("seq".to_string(), Json::Num(self.next_seq() as f64)),
            ("type".to_string(), Json::from("response")),
            ("request_seq".to_string(), Json::Num(request_seq as f64)),
            ("success".to_string(), Json::Bool(success)),
            ("command".to_string(), Json::from(command)),
            ("body".to_string(), body),
        ];
        if let Some(text) = message {
            pairs.push(("message".to_string(), Json::from(text)));
        }
        self.write_message(&Json::Obj(pairs));
    }

    fn event(&mut self, event: &str, body: Json) {
        let seq = self.next_seq();
        self.write_message(&Json::obj(vec![
            ("seq", Json::Num(seq as f64)),
            ("type", Json::from("event")),
            ("event", Json::from(event)),
            ("body", body),
        ]));
    }

    fn unsupported(&mut self, request_seq: i64, command: &str) {
        let detail = format!(
            "unsupported in bytecode-only DAP phase 1: {command} needs a paused debuggee; \
             the VM has no pause/step hooks and no native debug symbols"
        );
        self.respond_command(
            request_seq,
            command,
            false,
            Json::obj(vec![(
                "error",
                Json::obj(vec![
                    ("id", Json::Num(UNSUPPORTED_ID as f64)),
                    ("format", Json::from(detail.as_str())),
                ]),
            )]),
            Some(&detail),
        );
    }

    fn image_for(&mut self, path: Option<&str>) -> Option<&ImageInfo> {
        if self.image.is_none() {
            if let Some(path) = path {
                match load_image(path) {
                    Ok(image) => self.image = Some(image),
                    Err(error) => eprintln!("un-dap: {error}"),
                }
            }
        }
        self.image.as_ref()
    }

    fn handle(&mut self, message: Json) {
        let command = message
            .get("command")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string();
        let request_seq = message
            .get("seq")
            .and_then(Json::as_f64)
            .unwrap_or(0.0) as i64;
        // DAP notifications have `"type": "event"`. Treat a message without a
        // type as a request so hand-written/smoke clients work too.
        if matches!(message.get("type").and_then(Json::as_str), Some("event")) {
            return;
        }
        let arguments = message.get("arguments");

        match command.as_str() {
            "initialize" => {
                self.respond_command(
                    request_seq,
                    &command,
                    true,
                    Json::obj(vec![
                        ("supportsConfigurationDoneRequest", Json::Bool(true)),
                        ("supportsConditionalBreakpoints", Json::Bool(false)),
                        ("supportsFunctionBreakpoints", Json::Bool(false)),
                        ("supportsDataBreakpoints", Json::Bool(false)),
                        ("supportsStepBack", Json::Bool(false)),
                        ("supportsRestartRequest", Json::Bool(false)),
                        ("supportsEvaluateForHovers", Json::Bool(false)),
                        ("supportsExceptionInfoRequest", Json::Bool(false)),
                        ("supportsLoadedSourcesRequest", Json::Bool(false)),
                        ("supportsReadMemoryRequest", Json::Bool(false)),
                        ("supportsDisassembleRequest", Json::Bool(false)),
                    ]),
                    None,
                );
                self.event("initialized", Json::Obj(Vec::new()));
            }
            "launch" => self.launch(request_seq, &command, arguments),
            "setBreakpoints" => self.set_breakpoints(request_seq, &command, arguments),
            "configurationDone" => {
                self.respond_command(request_seq, &command, true, Json::Obj(Vec::new()), None);
            }
            "threads" => {
                self.respond_command(
                    request_seq,
                    &command,
                    true,
                    Json::obj(vec![(
                        "threads",
                        Json::Arr(vec![Json::obj(vec![
                            ("id", Json::Num(1.0)),
                            ("name", Json::from("un main")),
                        ])]),
                    )]),
                    None,
                );
            }
            "disconnect" => {
                self.respond_command(request_seq, &command, true, Json::Obj(Vec::new()), None);
                if let Some(kill) = &self.kill_tx {
                    let _ = kill.send(());
                }
                if !self.child_ended && !self.exited_emitted {
                    self.event("terminated", Json::Obj(Vec::new()));
                    self.child_ended = true;
                }
                self.done = true;
            }
            // These all require a suspended VM; see module docs.
            "stackTrace"
            | "scopes"
            | "variables"
            | "continue"
            | "next"
            | "stepIn"
            | "stepOut"
            | "pause"
            | "evaluate"
            | "setExpression"
            | "setExceptionBreakpoints"
            | "setFunctionBreakpoints"
            | "exceptionInfo"
            | "source"
            | "restart"
            | "attach" => self.unsupported(request_seq, &command),
            unknown => {
                let detail = format!("unknown DAP command: {unknown}");
                self.respond_command(
                    request_seq,
                    &command,
                    false,
                    Json::Obj(Vec::new()),
                    Some(&detail),
                );
            }
        }
    }

    fn launch(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let program = arguments
            .and_then(|args| args.get("program"))
            .and_then(Json::as_str)
            .or_else(|| {
                arguments
                    .and_then(|args| args.get("__program"))
                    .and_then(Json::as_str)
            })
            .or_else(|| self.program.as_deref())
            .map(str::to_string);
        let Some(program) = program else {
            self.respond_command(
                request_seq,
                command,
                false,
                Json::Obj(Vec::new()),
                Some("launch requires arguments.program (path to a .un script)"),
            );
            return;
        };

        self.program = Some(program.clone());
        match load_image(&program) {
            Ok(image) => self.image = Some(image),
            Err(error) => eprintln!("un-dap: breakpoints cannot be verified: {error}"),
        }

        let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("un.exe"));
        let child = Command::new(executable)
            .arg("run")
            .arg(&program)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match child {
            Ok(child) => {
                let (kill_tx, kill_rx) = mpsc::channel();
                let events = self.events.clone();
                thread::spawn(move || monitor_child(child, kill_rx, events));
                self.kill_tx = Some(kill_tx);
                self.respond_command(request_seq, command, true, Json::Obj(Vec::new()), None);
            }
            Err(error) => {
                let detail = format!("cannot start `un run {program}`: {error}");
                self.respond_command(
                    request_seq,
                    command,
                    false,
                    Json::Obj(Vec::new()),
                    Some(&detail),
                );
            }
        }
    }

    fn set_breakpoints(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let source_path = arguments
            .and_then(|args| args.get("source"))
            .and_then(|source| source.get("path"))
            .and_then(Json::as_str);
        let mut lines: Vec<i64> = arguments
            .and_then(|args| args.get("breakpoints"))
            .and_then(Json::as_arr)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        item.get("line")
                            .and_then(Json::as_f64)
                            .map(|line| line as i64)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if lines.is_empty() {
            if let Some(values) = arguments
                .and_then(|args| args.get("lines"))
                .and_then(Json::as_arr)
            {
                lines = values
                    .iter()
                    .filter_map(|value| value.as_f64().map(|line| line as i64))
                    .collect();
            }
        }

        let verified_lines: Option<BTreeSet<usize>> = self
            .image_for(source_path)
            .map(|image| image.mapped_lines.clone());
        let breakpoints: Vec<Json> = lines
            .iter()
            .map(|line| {
                let id = self.next_breakpoint;
                self.next_breakpoint += 1;
                let (verified, message) = match &verified_lines {
                    Some(lines) if lines.contains(&(*line as usize)) => (true, None),
                    Some(_) => (
                        false,
                        Some(format!(
                            "no .unbc instruction maps to source line {line} \
                             (bytecode-only source-map check)"
                        )),
                    ),
                    None => (
                        false,
                        Some("program bytecode is unavailable; launch a valid .un script first".to_string()),
                    ),
                };
                let mut fields = vec![
                    ("id".to_string(), Json::Num(id as f64)),
                    ("verified".to_string(), Json::Bool(verified)),
                    ("line".to_string(), Json::Num(*line as f64)),
                ];
                if let Some(path) = source_path {
                    fields.push((
                        "source".to_string(),
                        Json::obj(vec![("path", Json::from(path))]),
                    ));
                }
                if let Some(message) = message {
                    fields.push(("message".to_string(), Json::from(message)));
                }
                Json::Obj(fields)
            })
            .collect();
        self.respond_command(
            request_seq,
            command,
            true,
            Json::obj(vec![("breakpoints", Json::Arr(breakpoints))]),
            None,
        );
    }

    fn process_event(&mut self, event: AdapterEvent) {
        match event {
            AdapterEvent::Message(body) => match parse_json(&body) {
                Ok(message) => self.handle(message),
                Err(error) => eprintln!("un-dap: invalid JSON message: {error}"),
            },
            AdapterEvent::Output { category, text } => {
                self.event("output", Json::obj(vec![("category", Json::from(category)), ("output", Json::from(text))]));
            }
            AdapterEvent::DebuggeeExited { code } => {
                if !self.exited_emitted {
                    self.emit_completion(code);
                }
            }
            AdapterEvent::InputClosed => self.done = true,
        }
    }

    fn emit_completion(&mut self, code: Option<i32>) {
        if !self.child_ended {
            self.event("terminated", Json::Obj(Vec::new()));
            self.child_ended = true;
        }
        self.event(
            "exited",
            Json::obj(vec![("exitCode", Json::Num(code.unwrap_or(0) as f64))]),
        );
        self.exited_emitted = true;
    }
}

/// Entry point used by `un dap` in `main.rs`.
pub fn run() -> i32 {
    let (tx, rx) = mpsc::channel::<AdapterEvent>();

    let stdin_tx = tx.clone();
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let mut buffer: Vec<u8> = Vec::with_capacity(16 * 1024);
        let mut chunk = [0u8; 8192];
        loop {
            match input.read(&mut chunk) {
                Ok(0) => {
                    let _ = stdin_tx.send(AdapterEvent::InputClosed);
                    break;
                }
                Ok(count) => {
                    buffer.extend_from_slice(&chunk[..count]);
                    while let Some(body) = take_message(&mut buffer) {
                        let _ = stdin_tx.send(AdapterEvent::Message(body));
                    }
                }
                Err(_) => {
                    let _ = stdin_tx.send(AdapterEvent::InputClosed);
                    break;
                }
            }
        }
    });

    let mut server = Server::new(tx);
    while !server.done {
        match rx.recv() {
            Ok(event) => server.process_event(event),
            Err(_) => break,
        }
    }

    // On disconnect the monitor may need a few milliseconds to kill/reap the
    // child and deliver its final events before the adapter process exits.
    if server.done && !server.exited_emitted && server.kill_tx.is_some() {
        let deadline = Instant::now() + Duration::from_millis(DRAIN_MS);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(event) => server.process_event(event),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if server.exited_emitted {
                break;
            }
        }
    }
    // The debuggee's status is reported via the DAP `exited` event; the
    // adapter itself exits cleanly after a normal protocol shutdown.
    0
}
