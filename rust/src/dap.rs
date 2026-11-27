//! Minimal Debug Adapter Protocol server over stdio — bytecode-only phase 2.
//!
//! This is an **opt-in** CLI (`un dap`) and does not change any default
//! execution path. The adapter accepts DAP's `Content-Length` framed JSON
//! messages and launches the requested `.un` script as a child process. The
//! child attaches the bytecode VM to a [`debug::Session`], so breakpoint,
//! step and pause requests suspend the interpreter at an instruction boundary
//! and publish a plain-data snapshot back to the adapter.
//!
//! The child uses a private line protocol (`UNDBG:` + JSON) on its stdout for
//! control traffic; plain program output is forwarded as DAP `output` events.
//! This keeps the adapter's own stdout free of script output, which would
//! otherwise corrupt DAP framing (`io.write` flushes to process stdout).
//!
//! Phase 2 supports `stackTrace` / `scopes` / `variables` from the current VM
//! frame, scope slots and globals, plus `continue` / `next` / `stepIn` /
//! `stepOut` / `pause` at bytecode-PC granularity. Values are summarised and
//! sensitive names are redacted; no object graph is executed while paused.
//! Breakpoints are verified against the `.unbc` source map before being
//! installed. Native symbols, DWARF and expression evaluation stay explicitly
//! `unsupported` (phase 3).

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use unvm::json::write_json_string;
use unvm::runtime::world;
use unvm::source::Source;
use unvm::vm::debug::{self, Command as DebugCommand, DebugSnapshot, Session};
use unvm::vm::{Outcome, VM};

const UNSUPPORTED_ID: i64 = 2001;
const NOT_PAUSED_ID: i64 = 2002;
const DRAIN_MS: u64 = 300;
const POLL_MS: u64 = 20;
const CHILD_MARKER: &str = "UNDBG:";
const CHILD_ENV: &str = "UN_DAP_CHILD";
const CHILD_PROGRAM_ENV: &str = "UN_DAP_PROGRAM";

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

    fn as_obj(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(entries) => Some(entries),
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

// ---- Debuggee child --------------------------------------------------------

enum AdapterEvent {
    Message(String),
    CommandFromParent(Json),
    ChildMessage(Json),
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

fn finish_debuggee(session: &Session, events: &Sender<AdapterEvent>, code: i32) {
    let text = world::stdout_text();
    if !text.is_empty() {
        world::stdout_clear();
        session.push_output(&text);
    }
    debug::detach();
    session.mark_done();
    let _ = events.send(AdapterEvent::DebuggeeExited { code: Some(code) });
}

/// Runs the script in-process under the debug session inside the child.
/// `World` is thread local, so `native::init` and the compile/run path all
/// happen on this thread.
fn run_debuggee(program: String, session: Arc<Session>, events: Sender<AdapterEvent>) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    unvm::native::init(cwd.to_str().unwrap_or("."));
    debug::attach(session.clone());

    let text = match std::fs::read_to_string(&program) {
        Ok(text) => text,
        Err(error) => {
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("cannot read {program}: {error}\n"),
            });
            finish_debuggee(&session, &events, 1);
            return;
        }
    };
    let source = Rc::new(Source::new(&program, &text));
    let compiled = match unvm::runner::compile_source(&source) {
        Ok(program) => program,
        Err(error) => {
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", error.message()),
            });
            finish_debuggee(&session, &events, 1);
            return;
        }
    };
    let mut vm = match VM::new(Rc::new(compiled), source.clone()) {
        Ok(vm) => vm,
        Err(message) => {
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("vm: {message}\n"),
            });
            finish_debuggee(&session, &events, 1);
            return;
        }
    };

    let outcome = vm.run();
    let code = match outcome {
        Outcome::Value(_) => 0,
        Outcome::Error(error) => {
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", error.display(&source)),
            });
            1
        }
        Outcome::Propagate(value, start, _length) => {
            let error = unvm::error::LangError::new(start, 0, unvm::vm::err_message(&value));
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", error.display(&source)),
            });
            1
        }
        Outcome::Return(_, start, _length) => {
            let error = unvm::error::LangError::new(start, 0, "'->' outside function");
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", error.display(&source)),
            });
            1
        }
        Outcome::Break(start, _length) | Outcome::Skip(start, _length) => {
            let detail = if matches!(outcome, Outcome::Break(..)) {
                "'break' outside loop"
            } else {
                "'skip' outside loop"
            };
            let error = unvm::error::LangError::new(start, 0, detail);
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", error.display(&source)),
            });
            1
        }
        Outcome::Panic(value) => {
            let _ = events.send(AdapterEvent::Output {
                category: "stderr",
                text: format!("{}\n", unvm::vm::panic_display(&value)),
            });
            1
        }
    };
    finish_debuggee(&session, &events, code);
}

// ---- Snapshot wire format (child -> adapter) --------------------------------

fn json_u64(value: Option<&Json>, key: &str) -> u64 {
    value
        .and_then(|object| object.get(key))
        .and_then(Json::as_f64)
        .unwrap_or(0.0) as u64
}

fn json_usize(value: Option<&Json>, key: &str) -> usize {
    json_u64(value, key) as usize
}

fn json_text(value: Option<&Json>, key: &str) -> String {
    value
        .and_then(|object| object.get(key))
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string()
}

fn snapshot_to_json(snapshot: &DebugSnapshot) -> Json {
    let frames: Vec<Json> = snapshot
        .frames
        .iter()
        .map(|frame| {
            let scopes: Vec<Json> = frame
                .scopes
                .iter()
                .map(|scope| {
                    Json::obj(vec![
                        ("name", Json::from(scope.name.as_str())),
                        (
                            "variables_reference",
                            Json::Num(scope.variables_reference as f64),
                        ),
                        ("expensive", Json::Bool(scope.expensive)),
                        (
                            "named_variables",
                            Json::Num(scope.named_variables as f64),
                        ),
                        (
                            "indexed_variables",
                            Json::Num(scope.indexed_variables as f64),
                        ),
                    ])
                })
                .collect();
            Json::obj(vec![
                ("id", Json::Num(frame.id as f64)),
                ("name", Json::from(frame.name.as_str())),
                ("path", Json::from(frame.path.as_str())),
                ("line", Json::Num(frame.line as f64)),
                ("column", Json::Num(frame.column as f64)),
                ("scopes", Json::Arr(scopes)),
            ])
        })
        .collect();
    let refs: Vec<(String, Json)> = snapshot
        .refs
        .iter()
        .map(|(reference, variables)| {
            let variables: Vec<Json> = variables
                .iter()
                .map(|variable| {
                    Json::obj(vec![
                        ("name", Json::from(variable.name.as_str())),
                        ("value", Json::from(variable.value.as_str())),
                        ("type_name", Json::from(variable.type_name.as_str())),
                        (
                            "variables_reference",
                            Json::Num(variable.variables_reference as f64),
                        ),
                    ])
                })
                .collect();
            (reference.to_string(), Json::Arr(variables))
        })
        .collect();
    Json::obj(vec![
        ("reason", Json::from(snapshot.reason.as_str())),
        ("thread_id", Json::Num(snapshot.thread_id as f64)),
        (
            "breakpoint_id",
            match snapshot.breakpoint_id {
                Some(id) => Json::Num(id as f64),
                None => Json::Null,
            },
        ),
        ("frames", Json::Arr(frames)),
        ("refs", Json::Obj(refs)),
    ])
}

fn snapshot_from_json(value: &Json) -> Option<DebugSnapshot> {
    use unvm::vm::debug::{DebugFrame, DebugScope, DebugVariable};
    let frames: Vec<DebugFrame> = value
        .get("frames")?
        .as_arr()?
        .iter()
        .map(|frame| DebugFrame {
            id: json_u64(Some(frame), "id"),
            name: json_text(Some(frame), "name"),
            path: json_text(Some(frame), "path"),
            line: json_usize(Some(frame), "line"),
            column: json_usize(Some(frame), "column"),
            scopes: frame
                .get("scopes")
                .and_then(Json::as_arr)
                .unwrap_or(&[])
                .iter()
                .map(|scope| DebugScope {
                    name: json_text(Some(scope), "name"),
                    variables_reference: json_u64(Some(scope), "variables_reference"),
                    expensive: scope
                        .get("expensive")
                        .is_some_and(|value| matches!(value, Json::Bool(true))),
                    named_variables: json_usize(Some(scope), "named_variables"),
                    indexed_variables: json_usize(Some(scope), "indexed_variables"),
                })
                .collect(),
        })
        .collect();
    let mut refs = std::collections::BTreeMap::new();
    if let Some(entries) = value.get("refs").and_then(Json::as_obj) {
        for (key, variables) in entries {
            let Ok(reference) = key.parse::<u64>() else {
                continue;
            };
            let variables: Vec<DebugVariable> = variables
                .as_arr()
                .unwrap_or(&[])
                .iter()
                .map(|variable| DebugVariable {
                    name: json_text(Some(variable), "name"),
                    value: json_text(Some(variable), "value"),
                    type_name: json_text(Some(variable), "type_name"),
                    variables_reference: json_u64(Some(variable), "variables_reference"),
                })
                .collect();
            refs.insert(reference, variables);
        }
    }
    Some(DebugSnapshot {
        reason: json_text(Some(value), "reason"),
        thread_id: json_u64(Some(value), "thread_id"),
        breakpoint_id: value
            .get("breakpoint_id")
            .and_then(Json::as_f64)
            .map(|id| id as i64),
        frames,
        refs,
    })
}

fn child_emit(value: &Json) {
    let mut out = io::stdout();
    // Leading newline keeps a control record on its own line even when the
    // previous script write did not end with one.
    let _ = out.write_all(b"\n");
    let _ = out.write_all(CHILD_MARKER.as_bytes());
    let _ = out.write_all(to_json(value).as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn child_handle_command(message: &Json, session: &Session) {
    match message.get("cmd").and_then(Json::as_str) {
        Some("breakpoints") => {
            let path = json_text(Some(message), "path");
            let lines: Vec<usize> = message
                .get("lines")
                .and_then(Json::as_arr)
                .unwrap_or(&[])
                .iter()
                .filter_map(|value| value.as_f64().map(|number| number as usize))
                .collect();
            let ids: Vec<i64> = message
                .get("ids")
                .and_then(Json::as_arr)
                .unwrap_or(&[])
                .iter()
                .filter_map(|value| value.as_f64().map(|number| number as i64))
                .collect();
            session.set_breakpoints(&path, &lines, &ids);
        }
        Some("continue") => session.send_command(DebugCommand::Continue),
        Some("next") => session.send_command(DebugCommand::Next),
        Some("stepIn") => session.send_command(DebugCommand::StepIn),
        Some("stepOut") => session.send_command(DebugCommand::StepOut),
        Some("pause") => session.send_command(DebugCommand::Pause),
        Some("disconnect") => session.send_command(DebugCommand::Detach),
        _ => {}
    }
}

/// Child-mode entry point: runs the VM with debug hooks and speaks the small
/// `UNDBG:` line protocol to the adapter process.
fn child_main() -> i32 {
    let program = std::env::var(CHILD_PROGRAM_ENV).unwrap_or_default();
    let session = Session::new();
    let (tx, rx) = mpsc::channel::<AdapterEvent>();

    let command_tx = tx.clone();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(line) if !line.trim().is_empty() => match parse_json(&line) {
                    Ok(message) => {
                        let _ = command_tx.send(AdapterEvent::CommandFromParent(message));
                    }
                    Err(error) => eprintln!("un-dap child: invalid command: {error}"),
                },
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let worker_session = session.clone();
    let worker_tx = tx.clone();
    let _ = thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .name("un-dap-debuggee".to_string())
        .spawn(move || run_debuggee(program, worker_session, worker_tx));

    let mut ended = false;
    while !ended {
        match rx.recv_timeout(Duration::from_millis(POLL_MS)) {
            Ok(AdapterEvent::CommandFromParent(message)) => {
                child_handle_command(&message, &session);
            }
            Ok(AdapterEvent::Output { category, text }) => {
                child_emit(&Json::obj(vec![
                    ("type", Json::from("output")),
                    ("category", Json::from(category)),
                    ("text", Json::from(text.as_str())),
                ]));
            }
            Ok(AdapterEvent::DebuggeeExited { code }) => {
                child_emit(&Json::obj(vec![
                    ("type", Json::from("exited")),
                    ("code", Json::Num(code.unwrap_or(0) as f64)),
                ]));
                ended = true;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                if let Some(snapshot) = session.take_notice() {
                    child_emit(&Json::obj(vec![
                        ("type", Json::from("stopped")),
                        ("snapshot", snapshot_to_json(&snapshot)),
                    ]));
                }
            }
            Err(RecvTimeoutError::Disconnected) => ended = true,
        }
    }
    0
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

// ---- Adapter server --------------------------------------------------------

struct Server {
    out: io::Stdout,
    events: Sender<AdapterEvent>,
    seq: i64,
    next_breakpoint: i64,
    program: Option<String>,
    image: Option<ImageInfo>,
    child_stdin: Option<ChildStdin>,
    snapshot: Option<DebugSnapshot>,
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
            child_stdin: None,
            snapshot: None,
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

    fn error_response(&mut self, request_seq: i64, command: &str, id: i64, detail: &str) {
        self.respond_command(
            request_seq,
            command,
            false,
            Json::obj(vec![(
                "error",
                Json::obj(vec![
                    ("id", Json::Num(id as f64)),
                    ("format", Json::from(detail)),
                ]),
            )]),
            Some(detail),
        );
    }

    fn unsupported(&mut self, request_seq: i64, command: &str) {
        let detail = format!(
            "unsupported in bytecode-only DAP phase 2: {command} needs native \
             symbols / DWARF (deferred to phase 3)"
        );
        self.error_response(request_seq, command, UNSUPPORTED_ID, &detail);
    }

    fn not_paused(&mut self, request_seq: i64, command: &str) {
        let detail = format!(
            "bytecode-only DAP phase 2: {command} requires a paused debuggee; \
             wait for a `stopped` event"
        );
        self.error_response(request_seq, command, NOT_PAUSED_ID, &detail);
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

    fn send_child_command(&mut self, message: &Json) {
        let Some(stdin) = self.child_stdin.as_mut() else {
            return;
        };
        let mut line = to_json(message);
        line.push('\n');
        let _ = stdin.write_all(line.as_bytes());
        let _ = stdin.flush();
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
                            ("id", Json::Num(debug::THREAD_ID as f64)),
                            ("name", Json::from("un main")),
                        ])]),
                    )]),
                    None,
                );
            }
            "disconnect" => {
                self.send_child_command(&Json::obj(vec![("cmd", Json::from("disconnect"))]));
                self.respond_command(request_seq, &command, true, Json::Obj(Vec::new()), None);
                self.done = true;
            }
            "stackTrace" => self.stack_trace(request_seq, &command, arguments),
            "scopes" => self.scopes(request_seq, &command, arguments),
            "variables" => self.variables(request_seq, &command, arguments),
            "continue" => self.run_command(request_seq, &command),
            "next" => self.run_command(request_seq, &command),
            "stepIn" => self.run_command(request_seq, &command),
            "stepOut" => self.run_command(request_seq, &command),
            "pause" => self.run_command(request_seq, &command),
            "evaluate"
            | "setExpression"
            | "setExceptionBreakpoints"
            | "setFunctionBreakpoints"
            | "exceptionInfo"
            | "source"
            | "restart"
            | "attach" => self.unsupported(request_seq, &command),
            unknown => {
                let detail = format!("unknown DAP command: {unknown}");
                self.error_response(request_seq, &command, UNSUPPORTED_ID, &detail);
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
            self.error_response(
                request_seq,
                command,
                UNSUPPORTED_ID,
                "launch requires arguments.program (path to a .un script)",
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
            .arg("dap")
            .env(CHILD_ENV, "1")
            .env(CHILD_PROGRAM_ENV, &program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match child {
            Ok(mut child) => {
                if let Some(stdin) = child.stdin.take() {
                    self.child_stdin = Some(stdin);
                }
                let stdout = child.stdout.take();
                let stdout_tx = self.events.clone();
                thread::spawn(move || {
                    let Some(stdout) = stdout else {
                        return;
                    };
                    for line in BufReader::new(stdout).lines() {
                        let Ok(line) = line else {
                            break;
                        };
                        if let Some(body) = line.strip_prefix(CHILD_MARKER) {
                            match parse_json(body) {
                                Ok(message) => {
                                    let _ = stdout_tx.send(AdapterEvent::ChildMessage(message));
                                }
                                Err(error) => eprintln!("un-dap: bad child message: {error}"),
                            }
                        } else if !line.is_empty() {
                            let _ = stdout_tx.send(AdapterEvent::Output {
                                category: "stdout",
                                text: format!("{line}\n"),
                            });
                        }
                    }
                });
                let stderr = child.stderr.take();
                let stderr_tx = self.events.clone();
                thread::spawn(move || forward_output(stderr, "stderr", stderr_tx));
                let exit_tx = self.events.clone();
                thread::spawn(move || {
                    let code = child
                        .wait()
                        .ok()
                        .and_then(|status| status.code());
                    let _ = exit_tx.send(AdapterEvent::DebuggeeExited { code });
                });
                self.respond_command(request_seq, command, true, Json::Obj(Vec::new()), None);
            }
            Err(error) => {
                let detail = format!("cannot start debuggee: {error}");
                self.error_response(request_seq, command, UNSUPPORTED_ID, &detail);
            }
        }
    }

    fn set_breakpoints(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let source_path: Option<String> = arguments
            .and_then(|args| args.get("source"))
            .and_then(|source| source.get("path"))
            .and_then(Json::as_str)
            .map(str::to_string)
            .or_else(|| self.program.clone());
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
            .image_for(source_path.as_deref())
            .map(|image| image.mapped_lines.clone());
        let mut installed_lines = Vec::new();
        let mut installed_ids = Vec::new();
        let breakpoints: Vec<Json> = lines
            .iter()
            .map(|line| {
                let id = self.next_breakpoint;
                self.next_breakpoint += 1;
                let (verified, message) = match &verified_lines {
                    Some(lines) if lines.contains(&(*line as usize)) => {
                        installed_lines.push(*line as usize);
                        installed_ids.push(id);
                        (true, None)
                    }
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
                if let Some(path) = source_path.as_deref() {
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
        self.send_child_command(&Json::obj(vec![
            ("cmd", Json::from("breakpoints")),
            (
                "path",
                Json::from(source_path.as_deref().unwrap_or("")),
            ),
            (
                "lines",
                Json::Arr(installed_lines.iter().map(|line| Json::Num(*line as f64)).collect()),
            ),
            (
                "ids",
                Json::Arr(installed_ids.iter().map(|id| Json::Num(*id as f64)).collect()),
            ),
        ]));
    }

    fn run_command(&mut self, request_seq: i64, command: &str) {
        self.send_child_command(&Json::obj(vec![("cmd", Json::from(command))]));
        let body = if command == "continue" {
            Json::obj(vec![("allThreadsContinued", Json::Bool(true))])
        } else {
            Json::Obj(Vec::new())
        };
        self.respond_command(request_seq, command, true, body, None);
    }

    fn stack_trace(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let Some(snapshot) = self.snapshot.clone() else {
            self.not_paused(request_seq, command);
            return;
        };
        let start = arguments
            .and_then(|args| args.get("startFrame"))
            .and_then(Json::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as usize;
        let levels = arguments
            .and_then(|args| args.get("levels"))
            .and_then(Json::as_f64)
            .map(|value| value.max(0.0) as usize);
        let total = snapshot.frames.len();
        let frames: Vec<Json> = snapshot
            .frames
            .iter()
            .skip(start)
            .take(levels.unwrap_or(usize::MAX))
            .map(|frame| {
                let file_name = Path::new(&frame.path)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| frame.path.clone());
                Json::obj(vec![
                    ("id", Json::Num(frame.id as f64)),
                    ("name", Json::from(frame.name.as_str())),
                    (
                        "source",
                        Json::obj(vec![
                            ("path", Json::from(frame.path.as_str())),
                            ("name", Json::from(file_name)),
                        ]),
                    ),
                    ("line", Json::Num(frame.line as f64)),
                    ("column", Json::Num(frame.column as f64)),
                ])
            })
            .collect();
        self.respond_command(
            request_seq,
            command,
            true,
            Json::obj(vec![
                ("stackFrames", Json::Arr(frames)),
                ("totalFrames", Json::Num(total as f64)),
            ]),
            None,
        );
    }

    fn scopes(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let Some(snapshot) = self.snapshot.clone() else {
            self.not_paused(request_seq, command);
            return;
        };
        let frame_id = arguments
            .and_then(|args| args.get("frameId"))
            .and_then(Json::as_f64)
            .unwrap_or(0.0) as u64;
        let Some(frame) = snapshot.frames.iter().find(|frame| frame.id == frame_id) else {
            let detail = format!("unknown frameId {frame_id}");
            self.error_response(request_seq, command, NOT_PAUSED_ID, &detail);
            return;
        };
        let scopes: Vec<Json> = frame
            .scopes
            .iter()
            .map(|scope| {
                Json::obj(vec![
                    ("name", Json::from(scope.name.as_str())),
                    (
                        "presentationHint",
                        Json::from(if scope.name == "Locals" {
                            "locals"
                        } else {
                            "globals"
                        }),
                    ),
                    (
                        "variablesReference",
                        Json::Num(scope.variables_reference as f64),
                    ),
                    ("expensive", Json::Bool(scope.expensive)),
                    ("namedVariables", Json::Num(scope.named_variables as f64)),
                    ("indexedVariables", Json::Num(scope.indexed_variables as f64)),
                ])
            })
            .collect();
        self.respond_command(
            request_seq,
            command,
            true,
            Json::obj(vec![("scopes", Json::Arr(scopes))]),
            None,
        );
    }

    fn variables(&mut self, request_seq: i64, command: &str, arguments: Option<&Json>) {
        let Some(snapshot) = self.snapshot.clone() else {
            self.not_paused(request_seq, command);
            return;
        };
        let reference = arguments
            .and_then(|args| args.get("variablesReference"))
            .and_then(Json::as_f64)
            .unwrap_or(0.0) as u64;
        let Some(variables) = snapshot.refs.get(&reference) else {
            let detail = format!("unknown variablesReference {reference}");
            self.error_response(request_seq, command, NOT_PAUSED_ID, &detail);
            return;
        };
        let variables: Vec<Json> = variables
            .iter()
            .map(|variable| {
                Json::obj(vec![
                    ("name", Json::from(variable.name.as_str())),
                    ("value", Json::from(variable.value.as_str())),
                    ("type", Json::from(variable.type_name.as_str())),
                    (
                        "variablesReference",
                        Json::Num(variable.variables_reference as f64),
                    ),
                ])
            })
            .collect();
        self.respond_command(
            request_seq,
            command,
            true,
            Json::obj(vec![
                ("variables", Json::Arr(variables)),
                ("namedVariables", Json::Num(snapshot.refs[&reference].len() as f64)),
            ]),
            None,
        );
    }

    fn emit_stopped(&mut self, snapshot: &DebugSnapshot) {
        let mut body = vec![
            ("reason", Json::from(snapshot.reason.as_str())),
            ("threadId", Json::Num(snapshot.thread_id as f64)),
        ];
        if let Some(id) = snapshot.breakpoint_id {
            body.push(("hitBreakpointIds", Json::Arr(vec![Json::Num(id as f64)])));
        }
        self.event("stopped", Json::obj(body));
    }

    fn process_event(&mut self, event: AdapterEvent) {
        match event {
            AdapterEvent::Message(body) => match parse_json(&body) {
                Ok(message) => self.handle(message),
                Err(error) => eprintln!("un-dap: invalid JSON message: {error}"),
            },
            AdapterEvent::ChildMessage(message) => match message.get("type").and_then(Json::as_str) {
                Some("stopped") => {
                    if let Some(snapshot) = message.get("snapshot").and_then(snapshot_from_json) {
                        self.snapshot = Some(snapshot.clone());
                        self.emit_stopped(&snapshot);
                    }
                }
                Some("output") => {
                    let category = json_text(Some(&message), "category");
                    let text = json_text(Some(&message), "text");
                    self.event(
                        "output",
                        Json::obj(vec![
                            ("category", Json::from(category.as_str())),
                            ("output", Json::from(text.as_str())),
                        ]),
                    );
                }
                _ => {}
            },
            AdapterEvent::Output { category, text } => {
                self.event("output", Json::obj(vec![("category", Json::from(category)), ("output", Json::from(text))]));
            }
            AdapterEvent::DebuggeeExited { code } => {
                if !self.exited_emitted {
                    self.emit_completion(code);
                }
            }
            AdapterEvent::CommandFromParent(_) | AdapterEvent::InputClosed => self.done = true,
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

/// Adapter entry point used by `un dap` in `main.rs`.
pub fn run() -> i32 {
    if std::env::var_os(CHILD_ENV).is_some() {
        return child_main();
    }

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
        match rx.recv_timeout(Duration::from_millis(POLL_MS)) {
            Ok(event) => server.process_event(event),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {}
        }
    }

    // On disconnect the child may need a few milliseconds to observe the
    // detach command and deliver its final events before the adapter exits.
    if server.done && !server.exited_emitted && server.child_stdin.is_some() {
        let deadline = Instant::now() + Duration::from_millis(DRAIN_MS);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok(event) => server.process_event(event),
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => break,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_json_roundtrip() {
        let text = r#"{"seq":3,"command":"launch","arguments":{"program":"x.un","lines":[1,2]},"ok":true}"#;
        let value = parse_json(text).expect("valid json");
        assert_eq!(value.get("command").and_then(Json::as_str), Some("launch"));
        assert_eq!(value.get("arguments").and_then(|a| a.get("lines")).and_then(Json::as_arr).map(|a| a.len()), Some(2));
        let encoded = to_json(&value);
        assert_eq!(parse_json(&encoded).unwrap().get("seq").and_then(Json::as_f64), Some(3.0));
    }

    #[test]
    fn take_message_waits_for_full_body() {
        let body = r#"{"command":"threads"}"#;
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut buffer = frame.as_bytes()[..frame.len() - 2].to_vec();
        assert_eq!(take_message(&mut buffer), None);
        buffer.extend_from_slice(&frame.as_bytes()[frame.len() - 2..]);
        assert_eq!(take_message(&mut buffer).as_deref(), Some(body));
        assert!(buffer.is_empty());
    }

    #[test]
    fn numbers_are_written_as_integers() {
        assert_eq!(to_json(&Json::Num(42.0)), "42");
        assert_eq!(to_json(&Json::Bool(false)), "false");
        assert_eq!(to_json(&Json::Null), "null");
    }

    #[test]
    fn snapshot_wire_roundtrip() {
        use unvm::vm::debug::{DebugFrame, DebugScope, DebugVariable};
        let snapshot = DebugSnapshot {
            reason: "breakpoint".to_string(),
            thread_id: debug::THREAD_ID,
            breakpoint_id: Some(7),
            frames: vec![DebugFrame {
                id: 1,
                name: "<module>".to_string(),
                path: "x.un".to_string(),
                line: 3,
                column: 1,
                scopes: vec![DebugScope {
                    name: "Locals".to_string(),
                    variables_reference: 1,
                    expensive: false,
                    named_variables: 1,
                    indexed_variables: 0,
                }],
            }],
            refs: std::collections::BTreeMap::from([(
                1u64,
                vec![DebugVariable {
                    name: "x".to_string(),
                    value: "1".to_string(),
                    type_name: "int".to_string(),
                    variables_reference: 0,
                }],
            )]),
        };
        let decoded = snapshot_from_json(&snapshot_to_json(&snapshot)).expect("roundtrip");
        assert_eq!(decoded.reason, "breakpoint");
        assert_eq!(decoded.breakpoint_id, Some(7));
        assert_eq!(decoded.frames[0].line, 3);
        assert_eq!(decoded.refs[&1][0].value, "1");
    }
}
