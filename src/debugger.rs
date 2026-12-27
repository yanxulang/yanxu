//! 可自动化的言序调试适配器。
//!
//! 传输和消息结构遵循 Debug Adapter Protocol 的核心约定，支持初始化、启动、
//! 源码断点、继续、单步（`next`/`stepIn`/`stepOut`）、调用栈、作用域变量及断开。
//! 默认通过字节码虚拟机（`vm`）运行，亦可通过 `launch.arguments.runtime = "interpreter"`
//! （或 `"解释器"`）切回树解释器调试，两者共享一致的语句前快照协议。

use crate::interpreter::{DebugHook, DebugSnapshot, Interpreter};
use crate::vm::{Vm, VmDebugHook, VmDebugSnapshot, VmValue};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub fn serve() -> io::Result<()> {
    Protocol::new(BufReader::new(io::stdin()), io::stdout()).serve()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DebugRuntime {
    Interpreter,
    Vm,
}

const EXPANDED_VAR_REF_BASE: usize = 10_000;

struct Protocol<R, W> {
    reader: R,
    writer: W,
    sequence: u64,
    program: Option<PathBuf>,
    runtime: DebugRuntime,
    program_args: Vec<String>,
    cwd: Option<PathBuf>,
    use_package_permissions: bool,
    breakpoints: HashMap<PathBuf, HashSet<usize>>,
    stop_on_entry: bool,
    step_depth: Option<usize>,
    step_into: bool,
    disconnected: bool,
    next_var_ref: usize,
    expanded_values: HashMap<usize, VmValue>,
}

enum RequestAction {
    Continue,
    Start,
    Disconnect,
}

enum PausedState<'a> {
    Interpreter(&'a DebugSnapshot),
    Vm(&'a VmDebugSnapshot),
}

impl<'a> PausedState<'a> {
    fn span(&self) -> &crate::source::Span {
        match self {
            Self::Interpreter(snapshot) => &snapshot.span,
            Self::Vm(snapshot) => &snapshot.span,
        }
    }

    fn frame_count(&self) -> usize {
        match self {
            Self::Interpreter(snapshot) => snapshot.frames.len(),
            Self::Vm(snapshot) => snapshot.frames.len(),
        }
    }
}

struct CwdGuard(Option<PathBuf>);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            let _ = std::env::set_current_dir(previous);
        }
    }
}

impl<R: BufRead + 'static, W: Write + 'static> Protocol<R, W> {
    fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            sequence: 1,
            program: None,
            runtime: DebugRuntime::Vm,
            program_args: Vec::new(),
            cwd: None,
            use_package_permissions: false,
            breakpoints: HashMap::new(),
            stop_on_entry: false,
            step_depth: None,
            step_into: false,
            disconnected: false,
            next_var_ref: EXPANDED_VAR_REF_BASE,
            expanded_values: HashMap::new(),
        }
    }

    fn clear_expanded_values(&mut self) {
        self.expanded_values.clear();
        self.next_var_ref = EXPANDED_VAR_REF_BASE;
    }

    fn register_expandable(&mut self, value: &VmValue) -> usize {
        if !Vm::debug_is_expandable(value) {
            return 0;
        }
        let id = self.next_var_ref;
        self.next_var_ref += 1;
        self.expanded_values.insert(id, value.clone());
        id
    }

    fn serve(mut self) -> io::Result<()> {
        while let Some(request) = read_message(&mut self.reader)? {
            match self.handle_top_request(&request)? {
                RequestAction::Continue => {}
                RequestAction::Start => self = self.run_program()?,
                RequestAction::Disconnect => break,
            }
        }
        Ok(())
    }

    fn handle_top_request(&mut self, request: &Value) -> io::Result<RequestAction> {
        let command = request.get("command").and_then(Value::as_str).unwrap_or("");
        match command {
            "initialize" => {
                self.respond(
                    request,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsTerminateRequest": true,
                        "supportsEvaluateForHovers": true
                    }),
                )?;
                self.event("initialized", json!({}))?;
            }
            "launch" => {
                let Some(program) = request
                    .pointer("/arguments/program")
                    .and_then(Value::as_str)
                else {
                    self.respond_error(request, "launch 须给出 arguments.program")?;
                    return Ok(RequestAction::Continue);
                };
                let runtime = match request
                    .pointer("/arguments/runtime")
                    .and_then(Value::as_str)
                {
                    None | Some("vm" | "bytecode" | "虚拟机") => DebugRuntime::Vm,
                    Some("interpreter" | "解释器") => DebugRuntime::Interpreter,
                    Some(other) => {
                        self.respond_error(
                            request,
                            &format!("不支持的调试运行时“{other}”，仅支持 vm 或 interpreter"),
                        )?;
                        return Ok(RequestAction::Continue);
                    }
                };
                self.program = Some(normalize_path(program));
                self.runtime = runtime;
                self.program_args = request
                    .pointer("/arguments/args")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                self.cwd = request
                    .pointer("/arguments/cwd")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .map(PathBuf::from);
                self.use_package_permissions = request
                    .pointer("/arguments/usePackagePermissions")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.stop_on_entry = request
                    .pointer("/arguments/stopOnEntry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.respond(request, json!({}))?;
            }
            "setBreakpoints" => self.set_breakpoints(request)?,
            "configurationDone" => {
                if self.program.is_none() {
                    self.respond_error(request, "尚未 launch 程序")?;
                } else {
                    self.respond(request, json!({}))?;
                    return Ok(RequestAction::Start);
                }
            }
            "disconnect" | "terminate" => {
                self.respond(request, json!({}))?;
                return Ok(RequestAction::Disconnect);
            }
            _ => self.respond_error(request, "此调试命令尚未支持")?,
        }
        Ok(RequestAction::Continue)
    }

    fn run_program(self) -> io::Result<Self> {
        let program = self.program.clone().expect("checked before run");
        let runtime = self.runtime;
        let program_args = self.program_args.clone();
        let cwd = self.cwd.clone();
        let use_package_permissions = self.use_package_permissions;
        let _cwd_guard = if let Some(target_cwd) = cwd {
            let previous = std::env::current_dir().ok();
            std::env::set_current_dir(&target_cwd)?;
            CwdGuard(previous)
        } else {
            CwdGuard(None)
        };
        let permissions = if use_package_permissions {
            crate::package::discover(&program)
                .ok()
                .flatten()
                .map(|manifest| manifest.permissions)
        } else {
            None
        };
        let shared = Rc::new(RefCell::new(self));
        let (result, buffered_output): (Result<(), String>, Vec<String>) = match runtime {
            DebugRuntime::Interpreter => {
                let mut interpreter = match permissions {
                    Some(perms) => Interpreter::silent_with_permissions(perms),
                    None => Interpreter::silent(),
                };
                interpreter.set_arguments(program_args);
                interpreter.set_debug_hook(Box::new(ProtocolHook {
                    protocol: shared.clone(),
                }));
                let result = crate::run_file_with(&mut interpreter, &program)
                    .map(|_| ())
                    .map_err(|error| error.to_string());
                interpreter.clear_debug_hook();
                let output = interpreter.take_output();
                (result, output)
            }
            DebugRuntime::Vm => {
                let mut vm = match permissions {
                    Some(perms) => Vm::silent_with_permissions(perms),
                    None => Vm::silent(),
                };
                vm.set_arguments(program_args);
                let out_protocol = shared.clone();
                vm.set_output_hook(Box::new(move |line| {
                    if let Ok(mut protocol) = out_protocol.try_borrow_mut()
                        && !protocol.disconnected
                    {
                        let _ = protocol.event(
                            "output",
                            json!({"category": "stdout", "output": format!("{line}\n")}),
                        );
                    }
                }));
                vm.set_vm_debug_hook(Box::new(VmProtocolHook {
                    protocol: shared.clone(),
                }));
                let result = run_file_vm_with(&mut vm, &program);
                vm.clear_vm_debug_hook();
                vm.clear_output_hook();
                // stdout 已通过 output_hook 实时流式推送，无需结束时重复发送。
                (result, Vec::new())
            }
        };

        let mut protocol = Rc::try_unwrap(shared)
            .map_err(|_| io::Error::other("调试协议仍被占用"))?
            .into_inner();
        for line in buffered_output {
            protocol.event(
                "output",
                json!({"category": "stdout", "output": format!("{line}\n")}),
            )?;
        }
        if let Err(error) = result
            && !protocol.disconnected
        {
            protocol.event(
                "output",
                json!({"category": "stderr", "output": format!("{error}\n")}),
            )?;
        }
        if !protocol.disconnected {
            protocol.event("terminated", json!({}))?;
        }
        Ok(protocol)
    }

    fn before_statement_state(&mut self, state: PausedState<'_>) -> io::Result<()> {
        if self.disconnected {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "调试已断开"));
        }
        let span = state.span();
        let source = normalize_path(&span.source.name);
        let breakpoint = self
            .breakpoints
            .get(&source)
            .is_some_and(|lines| lines.contains(&span.line));
        let should_step = self.step_into
            || self
                .step_depth
                .is_some_and(|depth| state.frame_count() <= depth);
        let reason = if self.stop_on_entry {
            self.stop_on_entry = false;
            Some("entry")
        } else if should_step {
            Some("step")
        } else if breakpoint {
            Some("breakpoint")
        } else {
            None
        };
        let Some(reason) = reason else {
            return Ok(());
        };
        self.step_into = false;
        self.step_depth = None;
        self.clear_expanded_values();
        self.event(
            "stopped",
            json!({"reason": reason, "threadId": 1, "allThreadsStopped": true}),
        )?;
        let result = self.pause(state);
        self.clear_expanded_values();
        result
    }

    fn pause(&mut self, state: PausedState<'_>) -> io::Result<()> {
        while let Some(request) = read_message(&mut self.reader)? {
            let command = request.get("command").and_then(Value::as_str).unwrap_or("");
            match command {
                "continue" => {
                    self.respond(&request, json!({"allThreadsContinued": true}))?;
                    self.event(
                        "continued",
                        json!({"threadId": 1, "allThreadsContinued": true}),
                    )?;
                    return Ok(());
                }
                "next" => {
                    self.step_depth = Some(state.frame_count());
                    self.respond(&request, json!({}))?;
                    return Ok(());
                }
                "stepIn" => {
                    self.step_into = true;
                    self.respond(&request, json!({}))?;
                    return Ok(());
                }
                "stepOut" => {
                    self.step_depth = Some(state.frame_count().saturating_sub(1));
                    self.respond(&request, json!({}))?;
                    return Ok(());
                }
                "stackTrace" => self.stack_trace(&request, &state)?,
                "scopes" => self.scopes(&request, &state)?,
                "variables" => self.variables(&request, &state)?,
                "evaluate" => self.evaluate(&request, &state)?,
                "setBreakpoints" => self.set_breakpoints(&request)?,
                "disconnect" | "terminate" => {
                    self.disconnected = true;
                    self.respond(&request, json!({}))?;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "调试已断开"));
                }
                _ => self.respond_error(&request, "暂停时不支持此调试命令")?,
            }
        }
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "调试客户端已断开",
        ))
    }

    fn stack_trace(&mut self, request: &Value, state: &PausedState<'_>) -> io::Result<()> {
        let frames: Vec<Value> = match state {
            PausedState::Interpreter(snapshot) => snapshot
                .frames
                .iter()
                .map(|frame| {
                    json!({
                        "id": frame.id,
                        "name": frame.name,
                        "line": frame.span.line,
                        "column": frame.span.column,
                        "source": source_descriptor(&frame.span.source.name)
                    })
                })
                .collect(),
            PausedState::Vm(snapshot) => snapshot
                .frames
                .iter()
                .map(|frame| {
                    json!({
                        "id": frame.id,
                        "name": frame.name,
                        "line": frame.span.line,
                        "column": frame.span.column,
                        "source": source_descriptor(&frame.span.source.name)
                    })
                })
                .collect(),
        };
        self.respond(
            request,
            json!({"stackFrames": frames, "totalFrames": frames.len()}),
        )
    }

    fn scopes(&mut self, request: &Value, state: &PausedState<'_>) -> io::Result<()> {
        let frame_id = request
            .pointer("/arguments/frameId")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        let has_frame = match state {
            PausedState::Interpreter(snapshot) => {
                snapshot.frames.iter().any(|frame| frame.id == frame_id)
            }
            PausedState::Vm(snapshot) => snapshot.frames.iter().any(|frame| frame.id == frame_id),
        };
        let scopes = if has_frame {
            vec![json!({
                "name": "可见变量",
                "presentationHint": "locals",
                "variablesReference": frame_id,
                "expensive": false
            })]
        } else {
            Vec::new()
        };
        self.respond(request, json!({"scopes": scopes}))
    }

    fn variables(&mut self, request: &Value, state: &PausedState<'_>) -> io::Result<()> {
        let reference = request
            .pointer("/arguments/variablesReference")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if let Some(container) = self.expanded_values.get(&reference).cloned() {
            let children = self.expand_container(&container);
            return self.respond(request, json!({"variables": children}));
        }
        let variables: Vec<Value> = match state {
            PausedState::Interpreter(snapshot) => snapshot
                .frames
                .iter()
                .find(|frame| frame.id == reference)
                .map(|frame| {
                    frame
                        .variables
                        .iter()
                        .map(|variable| {
                            json!({
                                "name": variable.name,
                                "value": variable.value,
                                "type": variable.type_name,
                                "variablesReference": 0
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            PausedState::Vm(snapshot) => {
                let mut entries = Vec::new();
                if let Some(frame) = snapshot.frames.iter().find(|frame| frame.id == reference) {
                    for variable in &frame.variables {
                        let var_ref = self.register_expandable(&variable.value);
                        entries.push(json!({
                            "name": variable.name,
                            "value": Vm::format_debug_value(&variable.value),
                            "type": variable.value.type_name(),
                            "variablesReference": var_ref
                        }));
                    }
                }
                entries
            }
        };
        self.respond(request, json!({"variables": variables}))
    }

    fn expand_container(&mut self, value: &VmValue) -> Vec<Value> {
        const MAX_PREVIEW_CHILDREN: usize = 256;
        Vm::debug_children(value, MAX_PREVIEW_CHILDREN)
            .into_iter()
            .map(|(name, child)| {
                let var_ref = self.register_expandable(&child);
                json!({
                    "name": name,
                    "value": Vm::format_debug_value(&child),
                    "type": child.type_name(),
                    "variablesReference": var_ref
                })
            })
            .collect()
    }

    fn evaluate(&mut self, request: &Value, state: &PausedState<'_>) -> io::Result<()> {
        let expression = request
            .pointer("/arguments/expression")
            .and_then(Value::as_str)
            .unwrap_or("");
        let frame_id = request
            .pointer("/arguments/frameId")
            .and_then(Value::as_u64)
            .map(|id| id as usize);
        match state {
            PausedState::Interpreter(snapshot) => {
                let variable = frame_id
                    .and_then(|id| snapshot.frames.iter().find(|frame| frame.id == id))
                    .and_then(|frame| frame.variables.iter().find(|v| v.name == expression))
                    .or_else(|| {
                        snapshot
                            .frames
                            .iter()
                            .flat_map(|frame| &frame.variables)
                            .find(|variable| variable.name == expression)
                    });
                if let Some(variable) = variable {
                    self.respond(
                        request,
                        json!({
                            "result": variable.value,
                            "type": variable.type_name,
                            "variablesReference": 0
                        }),
                    )
                } else {
                    self.respond_error(request, "当前作用域没有此变量")
                }
            }
            PausedState::Vm(snapshot) => {
                let selected_frame = frame_id
                    .and_then(|id| snapshot.frames.iter().find(|frame| frame.id == id))
                    .or_else(|| snapshot.frames.first());
                let direct = selected_frame
                    .and_then(|frame| frame.variables.iter().find(|v| v.name == expression))
                    .or_else(|| {
                        snapshot
                            .frames
                            .iter()
                            .flat_map(|frame| &frame.variables)
                            .find(|variable| variable.name == expression)
                    });
                if let Some(variable) = direct {
                    let var_ref = self.register_expandable(&variable.value);
                    return self.respond(
                        request,
                        json!({
                            "result": Vm::format_debug_value(&variable.value),
                            "type": variable.value.type_name(),
                            "variablesReference": var_ref
                        }),
                    );
                }
                let scope_vars = selected_frame
                    .map(|frame| frame.variables.as_slice())
                    .unwrap_or(&[]);
                match Vm::evaluate_debug_expression(scope_vars, expression) {
                    Ok(value) => {
                        let var_ref = self.register_expandable(&value);
                        self.respond(
                            request,
                            json!({
                                "result": Vm::format_debug_value(&value),
                                "type": value.type_name(),
                                "variablesReference": var_ref
                            }),
                        )
                    }
                    Err(message) => self.respond_error(request, &message),
                }
            }
        }
    }

    fn set_breakpoints(&mut self, request: &Value) -> io::Result<()> {
        let Some(path) = request
            .pointer("/arguments/source/path")
            .and_then(Value::as_str)
        else {
            return self.respond_error(request, "setBreakpoints 须给出 source.path");
        };
        let path = normalize_path(path);
        let lines = request
            .pointer("/arguments/breakpoints")
            .and_then(Value::as_array)
            .map(|breakpoints| {
                breakpoints
                    .iter()
                    .filter_map(|breakpoint| breakpoint.get("line").and_then(Value::as_u64))
                    .map(|line| line as usize)
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        let breakpoints = lines
            .iter()
            .map(|line| json!({"verified": true, "line": line, "source": source_descriptor(&path.to_string_lossy())}))
            .collect::<Vec<_>>();
        self.breakpoints.insert(path, lines);
        self.respond(request, json!({"breakpoints": breakpoints}))
    }

    fn respond(&mut self, request: &Value, body: Value) -> io::Result<()> {
        let response = json!({
            "seq": self.next_sequence(),
            "type": "response",
            "request_seq": request.get("seq").and_then(Value::as_u64).unwrap_or(0),
            "success": true,
            "command": request.get("command").and_then(Value::as_str).unwrap_or(""),
            "body": body
        });
        send(&mut self.writer, &response)
    }

    fn respond_error(&mut self, request: &Value, message: &str) -> io::Result<()> {
        let response = json!({
            "seq": self.next_sequence(),
            "type": "response",
            "request_seq": request.get("seq").and_then(Value::as_u64).unwrap_or(0),
            "success": false,
            "command": request.get("command").and_then(Value::as_str).unwrap_or(""),
            "message": message
        });
        send(&mut self.writer, &response)
    }

    fn event(&mut self, event: &str, body: Value) -> io::Result<()> {
        let message = json!({
            "seq": self.next_sequence(),
            "type": "event",
            "event": event,
            "body": body
        });
        send(&mut self.writer, &message)
    }

    fn next_sequence(&mut self) -> u64 {
        let current = self.sequence;
        self.sequence += 1;
        current
    }
}

struct ProtocolHook<R, W> {
    protocol: Rc<RefCell<Protocol<R, W>>>,
}

impl<R: BufRead + 'static, W: Write + 'static> DebugHook for ProtocolHook<R, W> {
    fn before_statement(&mut self, snapshot: &DebugSnapshot) -> Result<(), String> {
        self.protocol
            .borrow_mut()
            .before_statement_state(PausedState::Interpreter(snapshot))
            .map_err(|error| error.to_string())
    }
}

struct VmProtocolHook<R, W> {
    protocol: Rc<RefCell<Protocol<R, W>>>,
}

impl<R: BufRead + 'static, W: Write + 'static> VmDebugHook for VmProtocolHook<R, W> {
    fn before_statement(&mut self, snapshot: &VmDebugSnapshot) -> Result<(), String> {
        self.protocol
            .borrow_mut()
            .before_statement_state(PausedState::Vm(snapshot))
            .map_err(|error| error.to_string())
    }
}

fn run_file_vm_with(vm: &mut Vm, path: &Path) -> Result<(), String> {
    let (canonical, source) = crate::read_module_source_file(path)?;
    let statements =
        crate::parse_named(&source, canonical.display().to_string()).map_err(|e| e.to_string())?;
    let chunk = crate::bytecode::compile(&statements).map_err(|e| e.to_string())?;
    let directory = canonical.parent().unwrap_or_else(|| Path::new("."));
    vm.execute_in_directory(&chunk, directory)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn normalize_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn source_descriptor(path: &str) -> Value {
    if path.starts_with('<') {
        json!({"name": path})
    } else {
        let path = normalize_path(path);
        json!({
            "name": path.file_name().and_then(|name| name.to_str()).unwrap_or("文卷"),
            "path": path
        })
    }
}

fn send(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        if let Some(value) = header
            .strip_prefix("Content-Length:")
            .and_then(|value| value.trim().parse::<usize>().ok())
        {
            length = Some(value);
        }
    }
    let length =
        length.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "缺少 Content-Length"))?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn framed(messages: &[Value]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for message in messages {
            let body = serde_json::to_vec(message).unwrap();
            write!(bytes, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
            bytes.extend(body);
        }
        bytes
    }

    fn run_dap_session(messages: &[Value]) -> Vec<Value> {
        let reader = Cursor::new(framed(messages));
        let writer = Rc::new(RefCell::new(Vec::new()));
        struct SharedWriter(Rc<RefCell<Vec<u8>>>);
        impl Write for SharedWriter {
            fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buffer);
                Ok(buffer.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        Protocol::new(reader, SharedWriter(writer.clone()))
            .serve()
            .unwrap();
        let mut cursor = Cursor::new(writer.borrow().clone());
        let mut responses = Vec::new();
        while let Some(message) = read_message(&mut cursor).unwrap() {
            responses.push(message);
        }
        responses
    }

    #[test]
    fn dap_breakpoint_step_stack_and_variables_are_automatable() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("yanxu-dap-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let program = root.join("调试.yx");
        fs::write(&program, "令 值：数 为 1；\n置 值 为 值 加 1；\n言 值；\n").unwrap();
        let messages = [
            json!({"seq":1,"type":"request","command":"initialize","arguments":{}}),
            json!({"seq":2,"type":"request","command":"launch","arguments":{"program":program}}),
            json!({"seq":3,"type":"request","command":"setBreakpoints","arguments":{"source":{"path":program},"breakpoints":[{"line":2}]}}),
            json!({"seq":4,"type":"request","command":"configurationDone","arguments":{}}),
            json!({"seq":5,"type":"request","command":"stackTrace","arguments":{"threadId":1}}),
            json!({"seq":6,"type":"request","command":"scopes","arguments":{"frameId":1}}),
            json!({"seq":7,"type":"request","command":"variables","arguments":{"variablesReference":1}}),
            json!({"seq":8,"type":"request","command":"next","arguments":{"threadId":1}}),
            json!({"seq":9,"type":"request","command":"continue","arguments":{"threadId":1}}),
            json!({"seq":10,"type":"request","command":"disconnect","arguments":{}}),
        ];
        let reader = Cursor::new(framed(&messages));
        let writer = Cursor::new(Vec::new());
        let protocol = Protocol::new(reader, writer);
        protocol.serve().unwrap();

        // 使用第二个纯内存执行取得响应，便于检查协议文本。
        let reader = Cursor::new(framed(&messages));
        let writer = Rc::new(RefCell::new(Vec::new()));
        struct SharedWriter(Rc<RefCell<Vec<u8>>>);
        impl Write for SharedWriter {
            fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
                self.0.borrow_mut().extend_from_slice(buffer);
                Ok(buffer.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        Protocol::new(reader, SharedWriter(writer.clone()))
            .serve()
            .unwrap();
        let output = String::from_utf8(writer.borrow().clone()).unwrap();
        assert_eq!(output.matches("\"event\":\"stopped\"").count(), 2);
        assert!(output.contains("\"name\":\"值\""));
        assert!(output.contains("\"value\":\"1\""));
        assert!(output.contains("\"event\":\"terminated\""));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dap_vm_matches_interpreter_for_breakpoints_step_in_step_out_and_variables() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("yanxu-dap-vm-{}-{unique}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let helper = root.join("工具.yx");
        fs::write(
            &helper,
            "公 法 加倍（入：数）：数 则\n    定 倍数：数 为 入 乘 2；\n    归 倍数；\n终\n",
        )
        .unwrap();
        let program = root.join("主.yx");
        fs::write(
            &program,
            "引「工具.yx」取 加倍；\n令 值：数 为 21；\n定 结果：数 为 加倍（值）；\n言 结果；\n",
        )
        .unwrap();

        let trace_for = |runtime: Option<&str>| {
            let launch_args = match runtime {
                Some(rt) => json!({"program": program, "runtime": rt}),
                None => json!({"program": program}),
            };
            let messages = [
                json!({"seq":1,"type":"request","command":"initialize","arguments":{}}),
                json!({"seq":2,"type":"request","command":"launch","arguments":launch_args}),
                json!({"seq":3,"type":"request","command":"setBreakpoints","arguments":{"source":{"path":helper},"breakpoints":[{"line":3}]}}),
                json!({"seq":4,"type":"request","command":"configurationDone","arguments":{}}),
                json!({"seq":5,"type":"request","command":"stackTrace","arguments":{"threadId":1}}),
                json!({"seq":6,"type":"request","command":"variables","arguments":{"variablesReference":1}}),
                json!({"seq":7,"type":"request","command":"evaluate","arguments":{"expression":"倍数"}}),
                json!({"seq":8,"type":"request","command":"stepOut","arguments":{"threadId":1}}),
                json!({"seq":9,"type":"request","command":"stackTrace","arguments":{"threadId":1}}),
                json!({"seq":10,"type":"request","command":"evaluate","arguments":{"expression":"结果"}}),
                json!({"seq":11,"type":"request","command":"continue","arguments":{"threadId":1}}),
                json!({"seq":12,"type":"request","command":"disconnect","arguments":{}}),
            ];
            run_dap_session(&messages)
        };

        let default_events = trace_for(None);
        let interp_events = trace_for(Some("interpreter"));
        let vm_events = trace_for(Some("vm"));
        assert_eq!(default_events, vm_events);

        for (label, events) in [
            ("default", &default_events),
            ("interpreter", &interp_events),
            ("vm", &vm_events),
        ] {
            let stopped: Vec<&str> = events
                .iter()
                .filter(|m| m["type"] == "event" && m["event"] == "stopped")
                .filter_map(|m| m["body"]["reason"].as_str())
                .collect();
            assert_eq!(stopped, vec!["breakpoint", "step"], "{label}: {events:?}");

            let stack1 = events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == 5)
                .unwrap();
            assert_eq!(stack1["body"]["stackFrames"][0]["line"], 3, "{label}");
            assert!(
                stack1["body"]["totalFrames"].as_u64().unwrap() >= 2,
                "{label}: {stack1}"
            );

            let vars = events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == 6)
                .unwrap();
            let var_list = vars["body"]["variables"].as_array().unwrap();
            assert!(
                var_list
                    .iter()
                    .any(|v| v["name"] == "入" && v["value"] == "21"),
                "{label}: {vars}"
            );
            assert!(
                var_list
                    .iter()
                    .any(|v| v["name"] == "倍数" && v["value"] == "42"),
                "{label}: {vars}"
            );

            let eval_inner = events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == 7)
                .unwrap();
            assert_eq!(eval_inner["body"]["result"], "42", "{label}");

            let stack2 = events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == 9)
                .unwrap();
            assert_eq!(
                stack2["body"]["stackFrames"][0]["line"], 4,
                "{label}: {stack2}"
            );

            let eval_outer = events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == 10)
                .unwrap();
            assert_eq!(eval_outer["body"]["result"], "42", "{label}");

            let stdout: String = events
                .iter()
                .filter(|m| {
                    m["type"] == "event"
                        && m["event"] == "output"
                        && m["body"]["category"] == "stdout"
                })
                .filter_map(|m| m["body"]["output"].as_str())
                .collect();
            assert_eq!(stdout, "42\n", "{label}");
            assert!(
                events
                    .iter()
                    .any(|m| m["type"] == "event" && m["event"] == "terminated"),
                "{label}"
            );
        }

        // 拒绝未知调试运行时
        let bad = run_dap_session(&[
            json!({"seq":1,"type":"request","command":"initialize","arguments":{}}),
            json!({"seq":2,"type":"request","command":"launch","arguments":{"program":program,"runtime":"unknown"}}),
            json!({"seq":3,"type":"request","command":"disconnect","arguments":{}}),
        ]);
        let bad_launch = bad
            .iter()
            .find(|m| m["type"] == "response" && m["request_seq"] == 2)
            .unwrap();
        assert_eq!(bad_launch["success"], false);

        fs::remove_dir_all(root).unwrap();
    }
}
