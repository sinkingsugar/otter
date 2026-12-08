//! The `Shell.*` shards over [`ShellSession`].
//!
//! Every shard but `Shell.IsAlive` is an async shard whose work runs on the
//! shared runtime's blocking pool (`otter_io::runtime::spawn_blocking`), so
//! a command that takes a while suspends only the waiting instance. The
//! operation owns a reference to the session, so the script may drop its
//! variable meanwhile; cancelling the instance stops the wait within one
//! slice (25 ms) and, for `Shell.Exec`, interrupts the command (Ctrl-C).

use std::sync::Arc;
use std::time::Duration;

use otter_core::compose::{Binding, ComposeCtx};
use otter_core::describe::{
  DefaultValue, Forms, InputDesc, OutputDesc, ParamDecl, Params, Requirement, ShardDesc, Targets,
  TypeName,
};
use otter_core::diagnostic::{Diagnostic, Phase};
use otter_core::fs_access::FsAccess;
use otter_core::instance::{Frames, InstanceCtx, LeafCtx};
use otter_core::object::ObjectRef;
use otter_core::shards::Operand;
use otter_core::shards::async_shard::{AsyncShard, async_type};
use otter_core::shards::leaf::{LeafShard, leaf_type};
use otter_core::signature::{Effects, Lifetime};
use otter_core::{
  Args, Composed, Error, Flow, Result, Shape, ShardType, Table, Type, Var, shard_doc,
};
use otter_io::runtime::{IoTask, runtime, spawn, spawn_blocking};

use super::SESSION;
#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
use super::pty::{PtyCommand, PtyTransport};
use super::shell::{DEFAULT_BUFFER_LIMIT, Dialect, ONE_LINE, Reply, ShellSession, Timing};
use super::transport::ShellTransport;
use crate::common::{CleanupGuard, duration_from_secs, resolve_cwd};
use crate::host::{ProcessHostService, ShellDecision, ShellRequest};
use crate::sandbox::{
  CompiledSandbox, ProcessSandbox, SANDBOX_PARAM, compose_optional_sandbox, eval_optional_sandbox,
  precheck_sandbox, resolve_effective_policy,
};

const OPERAND: Forms = Forms::LITERAL.or(Forms::VARIABLE);
const SESSION_TYPES: &[TypeName] = &[TypeName::Object(&SESSION)];
const SECONDS: &[TypeName] = &[TypeName::Int, TypeName::Float];
const STRING: &[TypeName] = &[TypeName::String];
const BOOL: &[TypeName] = &[TypeName::Bool];
const INT: &[TypeName] = &[TypeName::Int];

const fn session_param() -> ParamDecl {
  ParamDecl::new(
    "session",
    shard_doc!("A variable holding the session, as `Shell.Open` output it."),
    Forms::VARIABLE,
    SESSION_TYPES,
    Requirement::Required,
  )
}

const fn raw_param() -> ParamDecl {
  ParamDecl::new(
    "raw",
    shard_doc!(
      "Keep terminal escape sequences (colors, cursor movement) and carriage returns in the output; by default they are stripped and the text is what a terminal would show."
    ),
    Forms::LITERAL,
    BOOL,
    Requirement::Default(DefaultValue::Bool(false)),
  )
}

const fn desc(
  name: &'static str,
  summary: &'static str,
  help: &'static str,
  params: &'static [ParamDecl],
  input: InputDesc,
  output: OutputDesc,
) -> ShardDesc {
  ShardDesc {
    name,
    version: 1,
    summary,
    help,
    params: Params::Declared(params),
    input,
    output,
    targets: Targets::NativeOnly,
    aliases: &[],
    effects: Effects::IO_WAIT,
    lifetime: Lifetime::Stateless,
  }
}

fn compose_error(
  args: &Args,
  shard: &str,
  param: &str,
  code: &'static str,
  message: String,
) -> Error {
  Error::Diagnostic(Box::new(
    Diagnostic::new(Phase::Compose, "compose-error", code, message)
      .shard(shard)
      .param(param, Some(args.param_index(param))),
  ))
}

/// The session variable's binding (its type was checked by the decoder and
/// `Operand::compose_arg`).
fn compose_session(args: &Args, shard: &str, ctx: &mut ComposeCtx<'_>) -> Result<Binding> {
  match Operand::compose_arg(args, "session", shard, ctx)? {
    (Operand::Bound(binding), _) => Ok(binding),
    (Operand::Const(_), _) => unreachable!("declared a variable"),
  }
}

/// The session a binding holds, as an owned reference.
fn session_of(ctx: &impl LeafCtx, binding: Binding, shard: &str) -> Result<ObjectRef> {
  let value = ctx.get(binding);
  match value.object_ref() {
    Some(object) if object.downcast_ref::<ShellSession>().is_some() => Ok(Arc::clone(object)),
    _ => Err(Error::Activation(format!(
      "{shard}: session must be a Shell.Session, got {}",
      value.type_of()
    ))),
  }
}

fn shell(object: &ObjectRef) -> &ShellSession {
  object
    .downcast_ref::<ShellSession>()
    .expect("checked by session_of")
}

/// An operation's session with a cleanup guard, entered before the task is
/// spawned and held until it ends. Fields drop in order: the session first
/// (whose last reference's `Drop` enters its own guard for the teardown),
/// then the guard, so `wait_for_cleanup` never sees zero in between.
struct Op {
  object: ObjectRef,
  _guard: CleanupGuard,
}

impl Op {
  fn new(object: ObjectRef) -> Op {
    Op {
      object,
      _guard: CleanupGuard::enter(),
    }
  }

  fn shell(&self) -> &ShellSession {
    shell(&self.object)
  }
}

/// Seconds, as a duration: a constant checked at compose, or a variable
/// checked at activation.
enum Seconds {
  Const(Duration),
  Bound(Binding),
}

/// A number of seconds as a duration (`crate::common::duration_from_secs`:
/// finite, not negative, positive unless `allow_zero`, not rounding to zero,
/// and small enough for a deadline). The message names `name`.
fn duration_of(value: &Var, name: &str, allow_zero: bool) -> std::result::Result<Duration, String> {
  let secs = match value {
    Var::Int(i) => *i as f64,
    Var::Float(f) => *f,
    other => {
      return Err(format!(
        "{name} must be an Int or a Float, got {}",
        other.type_of()
      ));
    }
  };
  duration_from_secs(secs, allow_zero, name).map_err(|m| format!("{m}, got {secs}"))
}

impl Seconds {
  fn compose(
    args: &Args,
    name: &str,
    shard: &str,
    allow_zero: bool,
    ctx: &mut ComposeCtx<'_>,
  ) -> Result<Seconds> {
    match Operand::compose_arg(args, name, shard, ctx)? {
      (Operand::Const(value), _) => duration_of(&value, name, allow_zero)
        .map(Seconds::Const)
        .map_err(|m| compose_error(args, shard, name, "invalid-argument-value", m)),
      (Operand::Bound(binding), _) => Ok(Seconds::Bound(binding)),
    }
  }

  fn get(&self, ctx: &impl Frames, name: &str, shard: &str, allow_zero: bool) -> Result<Duration> {
    match self {
      Seconds::Const(d) => Ok(*d),
      Seconds::Bound(binding) => duration_of(&ctx.get(*binding), name, allow_zero)
        .map_err(|m| Error::Activation(format!("{shard}: {m}"))),
    }
  }
}

/// A terminal dimension: 1 to 65535.
fn dimension(value: i64) -> std::result::Result<u16, String> {
  match u16::try_from(value) {
    Ok(v) if v >= 1 => Ok(v),
    _ => Err(format!("must be between 1 and 65535, got {value}")),
  }
}

fn no_nul(text: &str, what: &str) -> std::result::Result<(), String> {
  if text.contains('\0') {
    return Err(format!("{what} must not contain NUL"));
  }
  Ok(())
}

// --- Shell.Open ---

static OPEN_PARAMS: &[ParamDecl] = &[
  ParamDecl::new(
    "shell",
    shard_doc!(
      "The shell to start: a name looked up in PATH or a path. Default: `bash` when it is in PATH, else `/bin/sh` (on Windows, `cmd.exe`)."
    ),
    OPERAND,
    STRING,
    Requirement::Optional,
  ),
  ParamDecl::new(
    "args",
    shard_doc!(
      "The shell's arguments, a sequence of Strings, used as given. Default: `[\"--norc\" \"--noprofile\"]` for bash and `[\"-f\"]` for zsh (no startup files, so a user's prompt themes and plugins cannot break or slow the session), none for other shells."
    ),
    OPERAND,
    &[TypeName::Seq],
    Requirement::Optional,
  ),
  ParamDecl::new(
    "cwd",
    shard_doc!(
      "The working directory, resolved through the mesh's `FsAccess` (relative to its root when confined). Default: the root when confined, else the process's working directory."
    ),
    OPERAND,
    STRING,
    Requirement::Optional,
  ),
  ParamDecl::new(
    "env",
    shard_doc!(
      "Environment variables set on top of the inherited environment: a table of Strings by name. The session sets `TERM=dumb`, `PAGER`/`GIT_PAGER=cat`, `VIRTUAL_ENV_DISABLE_PROMPT=1` and `CONDA_CHANGEPS1=false` unless given here."
    ),
    OPERAND,
    &[TypeName::Table],
    Requirement::Optional,
  ),
  ParamDecl::new(
    "rows",
    shard_doc!("Terminal rows, 1 to 65535."),
    Forms::LITERAL,
    INT,
    Requirement::Default(DefaultValue::Int(24)),
  ),
  ParamDecl::new(
    "cols",
    shard_doc!("Terminal columns, 1 to 65535."),
    Forms::LITERAL,
    INT,
    Requirement::Default(DefaultValue::Int(80)),
  ),
  ParamDecl::new(
    "timeout",
    shard_doc!("Seconds to wait for the shell's first prompt; positive."),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(10)),
  ),
  SANDBOX_PARAM,
];

/// Environment variables: constant (checked at compose) or a table variable
/// checked at activation.
enum Env {
  Const(Vec<(String, String)>),
  Bound(Binding),
}

fn env_pairs(value: &Var) -> std::result::Result<Vec<(String, String)>, String> {
  let Some(table) = value.as_table() else {
    return Err(format!("env must be a table, got {}", value.type_of()));
  };
  let mut pairs = Vec::with_capacity(table.len());
  for (name, value) in table.iter() {
    let Some(text) = value.as_str() else {
      return Err(format!(
        "env variable {name} must be a String, got {}",
        value.type_of()
      ));
    };
    if name.is_empty() || name.contains('=') || name.contains('\0') {
      return Err(format!("invalid environment variable name {name:?}"));
    }
    no_nul(text, &format!("env variable {name}"))?;
    pairs.push((name.to_string(), text.to_string()));
  }
  Ok(pairs)
}

fn arg_list(value: &Var) -> std::result::Result<Vec<String>, String> {
  let Some(items) = value.as_seq() else {
    return Err(format!("args must be a sequence, got {}", value.type_of()));
  };
  items
    .iter()
    .map(|item| match item.as_str() {
      Some(text) => no_nul(text, "an argument").map(|()| text.to_string()),
      None => Err(format!("args must be Strings, got {}", item.type_of())),
    })
    .collect()
}

pub struct OpenCompiled {
  shell: Option<Operand>,
  args: Option<Operand>,
  cwd: Option<Operand>,
  env: Option<Env>,
  rows: u16,
  cols: u16,
  timeout: Seconds,
  sandbox: Option<CompiledSandbox>,
}

pub struct Open;

const OPEN_NAME: &str = "Shell.Open";

impl AsyncShard for Open {
  type Compiled = OpenCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    OPEN_NAME,
    shard_doc!(
      "Starts a persistent interactive shell on a pseudo-terminal and outputs the session."
    ),
    shard_doc!(
      "The shell keeps its state (directory, variables, functions, background jobs) across `Shell.Exec` calls. The session sets a unique prompt marker, turns terminal echo, canonical line input (so long command lines are not cut; Ctrl-C still interrupts, but Ctrl-D is no end of input) and line editing off and keeps history out of the user's file, then waits for the prompt. Supported shells: bash, zsh, dash and other POSIX `sh` (ash, ksh), `cmd.exe` and PowerShell; fish, nu and tcsh are not (their prompt and status syntax differ). The shell ends when the session is closed (`Shell.Close`) or its last reference is dropped. Confinement is governed by the mesh's `ProcessSandbox` service and the optional `sandbox` parameter."
    ),
    OPEN_PARAMS,
    InputDesc::Ignored,
    OutputDesc::Fixed(TypeName::Object(&SESSION)),
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<OpenCompiled>> {
    let shard = OPEN_NAME;
    let shell = Operand::compose_optional_arg(args, "shell", shard, ctx)?.map(|(op, _)| op);
    if let Some(Operand::Const(value)) = &shell
      && value
        .as_str()
        .is_some_and(|s| s.is_empty() || s.contains('\0'))
    {
      return Err(compose_error(
        args,
        shard,
        "shell",
        "invalid-argument-value",
        "shell must be a non-empty program name or path".into(),
      ));
    }
    let shell_args = match Operand::compose_optional_arg(args, "args", shard, ctx)? {
      None => None,
      Some((Operand::Const(value), _)) => {
        arg_list(&value)
          .map_err(|m| compose_error(args, shard, "args", "invalid-argument-value", m))?;
        Some(Operand::Const(value))
      }
      Some((Operand::Bound(binding), ty)) => {
        if !Type::seq(Type::string()).accepts(ty) && !ty.accepts(Type::seq(Type::string())) {
          return Err(compose_error(
            args,
            shard,
            "args",
            "wrong-variable-type",
            format!("args must be a sequence of Strings, got {ty}"),
          ));
        }
        Some(Operand::Bound(binding))
      }
    };
    let cwd = Operand::compose_optional_arg(args, "cwd", shard, ctx)?.map(|(op, _)| op);
    let env = match Operand::compose_optional_arg(args, "env", shard, ctx)? {
      None => None,
      Some((Operand::Const(value), _)) => {
        Some(Env::Const(env_pairs(&value).map_err(|m| {
          compose_error(args, shard, "env", "invalid-argument-value", m)
        })?))
      }
      Some((Operand::Bound(binding), ty)) => {
        let strings = ty.as_table().is_some_and(|t| {
          t.keys
            .iter()
            .map(|(_, ty)| *ty)
            .chain(t.rest)
            .all(|ty| ty.accepts(Type::string()))
        });
        if !strings {
          return Err(compose_error(
            args,
            shard,
            "env",
            "wrong-variable-type",
            format!("env must be a table of Strings, got {ty}"),
          ));
        }
        Some(Env::Bound(binding))
      }
    };
    let dim = |name: &str| {
      dimension(args.int(name).expect("decoded dimension")).map_err(|m| {
        compose_error(
          args,
          shard,
          name,
          "invalid-argument-value",
          format!("{name} {m}"),
        )
      })
    };
    let rows = dim("rows")?;
    let cols = dim("cols")?;
    let timeout = Seconds::compose(args, "timeout", shard, false, ctx)?;
    let sandbox = compose_optional_sandbox(args, shard, ctx)?;
    Ok(Composed {
      compiled: OpenCompiled {
        shell,
        args: shell_args,
        cwd,
        env,
        rows,
        cols,
        timeout,
        sandbox,
      },
      output: SESSION.to_type(),
    })
  }

  fn start(c: &OpenCompiled, ctx: &mut impl LeafCtx, _: &Var) -> Result<IoTask> {
    let shard = OPEN_NAME;
    let text = |op: &Option<Operand>, what: &str| -> Result<Option<String>> {
      match op.as_ref().map(|op| op.get(ctx)) {
        None => Ok(None),
        Some(Var::String(ref s)) => Ok(Some(s.to_string())),
        Some(other) => Err(Error::Activation(format!(
          "{shard}: {what} must be a String, got {}",
          other.type_of()
        ))),
      }
    };
    let program = text(&c.shell, "shell")?;
    if program
      .as_deref()
      .is_some_and(|p| p.is_empty() || p.contains('\0'))
    {
      return Err(Error::Activation(format!(
        "{shard}: shell must be a non-empty program name or path"
      )));
    }
    let cwd = text(&c.cwd, "cwd")?;
    let shell_args = match &c.args {
      None => None,
      Some(op) => {
        Some(arg_list(&op.get(ctx)).map_err(|m| Error::Activation(format!("{shard}: {m}")))?)
      }
    };
    let env = match &c.env {
      None => Vec::new(),
      Some(Env::Const(pairs)) => pairs.clone(),
      Some(Env::Bound(binding)) => {
        env_pairs(&ctx.get(*binding)).map_err(|m| Error::Activation(format!("{shard}: {m}")))?
      }
    };
    let timeout = c.timeout.get(ctx, "timeout", shard, false)?;
    let (rows, cols) = (c.rows, c.cols);
    // Owned by the operation, so releasing the instance cannot release it.
    let access = FsAccess::of(ctx.services());
    let root_sandbox = ProcessSandbox::of(ctx.services()).and_then(|svc| svc.policy());
    let shard_sandbox = eval_optional_sandbox(c.sandbox.as_ref(), ctx, shard)?;
    precheck_sandbox(root_sandbox.as_ref(), shard_sandbox.as_ref(), shard)?;
    let host = ProcessHostService::of(ctx.services());
    // Entered before the task is spawned and held until it ends, so a
    // host waiting for cleanup never sees zero while a shell starts.
    let op_guard = CleanupGuard::enter();
    Ok(spawn(move |cancel| async move {
      let _op_guard = op_guard;
      let cancelled_err = || format!("{shard}: cancelled");
      if cancel.is_cancelled() {
        return Err(cancelled_err());
      }
      // Resolve working directory and effective sandbox off the async worker.
      let resolving = runtime().spawn_blocking(move || {
        // Always explicit (the process's current directory when unconfined
        // and not given): `portable-pty` would otherwise start in `$HOME`.
        let dir = resolve_cwd(&access, cwd.as_deref())?;
        let sandbox = if root_sandbox.is_none() && shard_sandbox.is_none() {
          None
        } else {
          resolve_effective_policy(root_sandbox.as_ref(), shard_sandbox.as_ref(), &access, &dir)?
        };
        Ok::<_, String>((dir, sandbox))
      });
      let (mut cwd, mut effective_sandbox) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(cancelled_err()),
        resolved = resolving => resolved
          .map_err(|e| format!("{shard}: resolving the working directory failed: {e}"))?
          .map_err(|m| format!("{shard}: {m}"))?,
      };
      if cancel.is_cancelled() {
        return Err(cancelled_err());
      }

      let mut program = program.unwrap_or_else(default_shell);
      let mut dialect = Dialect::of_shell(&program);
      let mut args = shell_args.unwrap_or_else(|| {
        dialect
          .default_args()
          .iter()
          .map(|s| s.to_string())
          .collect()
      });
      let mut env = env;
      for (key, value) in [
        ("TERM", "dumb"),
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        // Environment activations must not prefix the prompt.
        ("VIRTUAL_ENV_DISABLE_PROMPT", "1"),
        ("CONDA_CHANGEPS1", "false"),
      ] {
        if !env.iter().any(|(k, _)| k == key) {
          env.push((key.to_string(), value.to_string()));
        }
      }

      let mut custom_transport: Option<Arc<dyn ShellTransport>> = None;
      if let Some(host) = host {
        let request = ShellRequest {
          program: program.clone(),
          args: args.clone(),
          dialect,
          cwd: cwd.clone(),
          env: env.clone(),
          rows,
          cols,
          timeout,
          sandbox: effective_sandbox.clone(),
        };
        let decision = tokio::select! {
          biased;
          _ = cancel.cancelled() => return Err(cancelled_err()),
          res = host.prepare_shell(&request, cancel.clone()) => {
            res.map_err(|m| format!("{shard}: {m}"))?
          }
        };
        if cancel.is_cancelled() {
          return Err(cancelled_err());
        }
        match decision {
          ShellDecision::Allow => {}
          ShellDecision::Rewrite {
            program: new_program,
            args: new_args,
            dialect: new_dialect,
            env: new_env,
            cwd: new_cwd,
            apply_builtin_sandbox,
          } => {
            program = new_program;
            args = new_args;
            if let Some(d) = new_dialect {
              dialect = d;
            }
            if let Some(e) = new_env {
              env = e;
            }
            if let Some(c) = new_cwd {
              cwd = c;
            }
            if !apply_builtin_sandbox {
              effective_sandbox = None;
            }
          }
          ShellDecision::Transport {
            transport,
            dialect: new_dialect,
          } => {
            if let Some(d) = new_dialect {
              dialect = d;
            }
            custom_transport = Some(transport);
          }
          ShellDecision::Deny(reason) => {
            return Err(format!("{shard}: {reason}"));
          }
        }
      }

      let cancel_for_start = cancel.clone();
      let starting = runtime().spawn_blocking(move || {
        let cancelled = || cancel_for_start.is_cancelled();
        if cancelled() {
          return Err(format!("{shard}: cancelled"));
        }
        let transport: Arc<dyn ShellTransport> = match custom_transport {
          Some(transport) => transport,
          None => spawn_local_pty(
            shard,
            program.clone(),
            args,
            cwd,
            env,
            rows,
            cols,
            effective_sandbox,
          )?,
        };
        let session = ShellSession::start(
          transport,
          dialect,
          timeout,
          DEFAULT_BUFFER_LIMIT,
          &cancelled,
        )
        .map_err(|m| format!("{shard}: {program}: {m}"))?;
        Ok(Var::object(session))
      });
      starting
        .await
        .map_err(|e| format!("{shard}: starting shell failed: {e}"))?
    }))
  }
}

#[cfg(not(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
)))]
#[allow(clippy::too_many_arguments)]
fn spawn_local_pty(
  shard: &str,
  program: String,
  args: Vec<String>,
  cwd: std::path::PathBuf,
  env: Vec<(String, String)>,
  rows: u16,
  cols: u16,
  sandbox: Option<crate::sandbox::SandboxPolicy>,
) -> std::result::Result<Arc<dyn ShellTransport>, String> {
  // `PtyTransport::spawn` checks the directory again right before it
  // starts the shell.
  let transport = PtyTransport::spawn(&PtyCommand {
    program,
    args,
    cwd: Some(cwd),
    env,
    rows,
    cols,
    sandbox,
  })
  .map_err(|m| format!("{shard}: {m}"))?;
  Ok(Arc::new(transport))
}

#[cfg(any(
  target_os = "ios",
  target_os = "tvos",
  target_os = "visionos",
  target_os = "watchos"
))]
#[allow(clippy::too_many_arguments)]
fn spawn_local_pty(
  shard: &str,
  _program: String,
  _args: Vec<String>,
  _cwd: std::path::PathBuf,
  _env: Vec<(String, String)>,
  _rows: u16,
  _cols: u16,
  _sandbox: Option<crate::sandbox::SandboxPolicy>,
) -> std::result::Result<Arc<dyn ShellTransport>, String> {
  Err(format!(
    "{shard}: local PTY spawning is not supported on this platform; register a ProcessHost service"
  ))
}

/// `bash` from PATH, else `/bin/sh`; `cmd.exe` on Windows.
fn default_shell() -> String {
  if cfg!(windows) {
    return std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
  }
  let found = std::env::var_os("PATH").and_then(|path| {
    std::env::split_paths(&path)
      .map(|dir| dir.join("bash"))
      .find(|candidate| candidate.is_file())
  });
  match found {
    Some(path) => path.to_string_lossy().into_owned(),
    None => "/bin/sh".into(),
  }
}

// --- Shell.Exec and Shell.Send ---

fn reply_type() -> Type {
  Type::fixed_table([
    ("exit-code", Type::int()),
    ("output", Type::string()),
    ("state", Type::string()),
  ])
}

fn shape_of(ty: Type) -> Shape {
  ty.as_table()
    .and_then(|t| t.shape)
    .expect("a fixed table has a shape")
}

fn reply_var(shape: Shape, reply: Reply) -> Var {
  // In the shape's (sorted) key order: exit-code, output, state.
  Var::from_table(Table::with_shape(
    shape,
    [
      Var::Int(reply.exit_code),
      Var::string(&reply.output),
      Var::string(reply.state.name()),
    ],
  ))
}

const REPLY_DOC: &str = shard_doc!(
  "{exit-code: Int output: String state: String}: state is \"completed\" (the prompt came back; exit-code is the command's), \"interactive\" (output went quiet first: the command waits for input, answer with Shell.Send; exit-code -1) or \"timeout\" (exit-code -1)"
);

static EXEC_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "timeout",
    shard_doc!("Seconds to wait for the command to complete; positive."),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(30)),
  ),
  ParamDecl::new(
    "interactive-timeout",
    shard_doc!(
      "Seconds of quiet output after which the command is taken to wait for input (state \"interactive\"); positive. A last line that asks (`Name? `, `Password:`, `[y/N]`) is taken so after 0.4 s."
    ),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(3)),
  ),
  raw_param(),
];

static SEND_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "newline",
    shard_doc!("Press Enter after the text."),
    Forms::LITERAL,
    BOOL,
    Requirement::Default(DefaultValue::Bool(true)),
  ),
  ParamDecl::new(
    "timeout",
    shard_doc!("Seconds to wait for the command to complete; positive."),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(30)),
  ),
  ParamDecl::new(
    "interactive-timeout",
    shard_doc!(
      "Seconds of quiet output after which the command is taken to wait for input again (state \"interactive\"); positive."
    ),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(2)),
  ),
  raw_param(),
];

pub struct TalkCompiled {
  session: Binding,
  newline: bool,
  timeout: Seconds,
  quiet: Seconds,
  raw: bool,
  shape: Shape,
}

/// `Shell.Exec` (`SEND` false) or `Shell.Send` (`SEND` true): type a line,
/// wait for the prompt.
pub struct Talk<const SEND: bool>;

pub type Exec = Talk<false>;
pub type SendInput = Talk<true>;

const EXEC_DESC: ShardDesc = desc(
  "Shell.Exec",
  shard_doc!(
    "Runs the input command line in the session's shell and outputs its output, exit code and state."
  ),
  shard_doc!(
    "Types the command at the prompt and waits for the prompt to come back, then reads the exit status (`$?`). State persists between calls: `cd`, exported variables and functions stay. The output is what the command printed, without the echoed command line, prompt markers or (unless `raw`) escape sequences, trailing line ends trimmed. A command that waits for input returns state \"interactive\": answer it with `Shell.Send`. If the previous command still runs (it was left interactive or timed out), it is interrupted with Ctrl-C first. One command line per call: input with a line break (or NUL) is refused (join statements with `;` or `&&`); the exit status is read after the prompt comes back, so a later line would race it. Cancelling the wire interrupts the command. Commands on one session run one at a time."
  ),
  EXEC_PARAMS,
  InputDesc::Types(STRING),
  OutputDesc::Dynamic(REPLY_DOC),
);

const SEND_DESC: ShardDesc = desc(
  "Shell.Send",
  shard_doc!(
    "Types the input text into what runs in the session (a command waiting for input) and outputs what follows, as Shell.Exec does."
  ),
  shard_doc!(
    "For a command `Shell.Exec` (or `Shell.Send`) left \"interactive\" or \"timeout\": types the text (and Enter, unless `newline: false`), then waits as `Shell.Exec` does: \"completed\" with the exit code when the prompt comes back, \"interactive\" when the command asks again, or \"timeout\". The output is what the command printed that no reply or `Shell.Read` reported yet. When that command has meanwhile completed (its prompt is back), the text is not typed (it would run as a command at the prompt): the reply is the command's completion, with its exit code. So `\"\" | Shell.Send(s newline: false)` resumes waiting for a quiet command (`sleep 5` left \"interactive\") and reads its real exit code."
  ),
  SEND_PARAMS,
  InputDesc::Types(STRING),
  OutputDesc::Dynamic(REPLY_DOC),
);

impl<const SEND: bool> AsyncShard for Talk<SEND> {
  type Compiled = TalkCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = if SEND { SEND_DESC } else { EXEC_DESC };

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<TalkCompiled>> {
    let shard = Self::DESC.name;
    let session = compose_session(args, shard, ctx)?;
    let timeout = Seconds::compose(args, "timeout", shard, false, ctx)?;
    let quiet = Seconds::compose(args, "interactive-timeout", shard, false, ctx)?;
    let output = reply_type();
    Ok(Composed {
      compiled: TalkCompiled {
        session,
        newline: if SEND {
          args.bool("newline").expect("decoded newline")
        } else {
          true
        },
        timeout,
        quiet,
        raw: args.bool("raw").expect("decoded raw"),
        shape: shape_of(output),
      },
      output,
    })
  }

  fn start(c: &TalkCompiled, ctx: &mut impl LeafCtx, input: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let Some(text) = input.as_str() else {
      return Err(Error::Activation(format!(
        "{shard}: the input must be a String"
      )));
    };
    if !SEND && text.contains(['\n', '\r', '\0']) {
      return Err(Error::Activation(ONE_LINE.into()));
    }
    let text = text.to_string();
    let object = Op::new(session_of(ctx, c.session, shard)?);
    let timing = Timing {
      timeout: c.timeout.get(ctx, "timeout", shard, false)?,
      quiet: c.quiet.get(ctx, "interactive-timeout", shard, false)?,
    };
    let (raw, newline, shape) = (c.raw, c.newline, c.shape);
    Ok(spawn_blocking(move |cancel| {
      let cancelled = || cancel.is_cancelled();
      let session = object.shell();
      let reply = if SEND {
        session.send(&text, newline, timing, raw, &cancelled)
      } else {
        session.exec(&text, timing, raw, &cancelled)
      };
      reply
        .map(|reply| reply_var(shape, reply))
        .map_err(|m| format!("{shard}: {m}"))
    }))
  }
}

// --- Shell.WaitFor ---

static WAIT_FOR_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "pattern",
    shard_doc!(
      "A regular expression (Rust `regex` syntax) to find in the output not read yet (escape sequences stripped unless `raw`)."
    ),
    OPERAND,
    STRING,
    Requirement::Required,
  ),
  ParamDecl::new(
    "timeout",
    shard_doc!("Seconds to wait for a match; positive."),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(10)),
  ),
  raw_param(),
];

enum Pattern {
  Const(regex::bytes::Regex),
  Bound(Binding),
}

fn compile_pattern(pattern: &str) -> std::result::Result<regex::bytes::Regex, String> {
  regex::bytes::Regex::new(pattern).map_err(|e| format!("invalid pattern: {e}"))
}

pub struct WaitForCompiled {
  session: Binding,
  pattern: Pattern,
  timeout: Seconds,
  raw: bool,
  shape: Shape,
}

pub struct WaitFor;

impl AsyncShard for WaitFor {
  type Compiled = WaitForCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    "Shell.WaitFor",
    shard_doc!(
      "Waits for output matching a regular expression and outputs `{matched: Bool output: String}`."
    ),
    shard_doc!(
      "Looks at the output not read yet (by `Shell.Read`, `Shell.WaitFor`, or the command calls, which read what they report). On a match, outputs the text through the match and marks it read; when the timeout passes or the shell exits first, outputs `matched: false` with the unread text, left unread. For servers and long jobs: start with `Shell.Exec` (it returns \"interactive\" once output pauses), then wait for `listening on`."
    ),
    WAIT_FOR_PARAMS,
    InputDesc::Ignored,
    OutputDesc::Dynamic(shard_doc!("{matched: Bool output: String}")),
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<WaitForCompiled>> {
    let shard = Self::DESC.name;
    let session = compose_session(args, shard, ctx)?;
    let pattern = match Operand::compose_arg(args, "pattern", shard, ctx)? {
      (Operand::Const(value), _) => Pattern::Const(
        compile_pattern(value.as_str().expect("decoded String"))
          .map_err(|m| compose_error(args, shard, "pattern", "invalid-argument-value", m))?,
      ),
      (Operand::Bound(binding), _) => Pattern::Bound(binding),
    };
    let timeout = Seconds::compose(args, "timeout", shard, false, ctx)?;
    let output = Type::fixed_table([("matched", Type::bool()), ("output", Type::string())]);
    Ok(Composed {
      compiled: WaitForCompiled {
        session,
        pattern,
        timeout,
        raw: args.bool("raw").expect("decoded raw"),
        shape: shape_of(output),
      },
      output,
    })
  }

  fn start(c: &WaitForCompiled, ctx: &mut impl LeafCtx, _: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let object = Op::new(session_of(ctx, c.session, shard)?);
    let pattern = match &c.pattern {
      Pattern::Const(regex) => Ok(regex.clone()),
      Pattern::Bound(binding) => match ctx.get(*binding) {
        Var::String(ref text) => Err(text.to_string()),
        other => {
          return Err(Error::Activation(format!(
            "{shard}: pattern must be a String, got {}",
            other.type_of()
          )));
        }
      },
    };
    let timeout = c.timeout.get(ctx, "timeout", shard, false)?;
    let (raw, shape) = (c.raw, c.shape);
    Ok(spawn_blocking(move |cancel| {
      let cancelled = || cancel.is_cancelled();
      let regex = match pattern {
        Ok(regex) => regex,
        Err(text) => compile_pattern(&text).map_err(|m| format!("{shard}: {m}"))?,
      };
      let found = object
        .shell()
        .wait_for(&regex, timeout, raw, &cancelled)
        .map_err(|m| format!("{shard}: {m}"))?;
      // In the shape's (sorted) key order: matched, output.
      Ok(Var::from_table(Table::with_shape(
        shape,
        [Var::Bool(found.matched), Var::string(&found.output)],
      )))
    }))
  }
}

// --- Shell.Read ---

static READ_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "timeout",
    shard_doc!(
      "Seconds to wait for some output when none is unread; 0 (the default) outputs what is buffered now without waiting. Not negative."
    ),
    OPERAND,
    SECONDS,
    Requirement::Default(DefaultValue::Int(0)),
  ),
  raw_param(),
];

pub struct ReadCompiled {
  session: Binding,
  timeout: Seconds,
  raw: bool,
}

pub struct Read;

impl AsyncShard for Read {
  type Compiled = ReadCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    "Shell.Read",
    shard_doc!("Outputs the session's output not read yet, and marks it read."),
    shard_doc!(
      "With `timeout: 0` (the default) outputs what is buffered now, maybe nothing; with a timeout, waits up to that long for some output first. Escape sequences are stripped unless `raw`. Output the buffer no longer holds (it keeps the last 256 KiB) is replaced by a truncation notice."
    ),
    READ_PARAMS,
    InputDesc::Ignored,
    OutputDesc::Fixed(TypeName::String),
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<ReadCompiled>> {
    let shard = Self::DESC.name;
    Ok(Composed {
      compiled: ReadCompiled {
        session: compose_session(args, shard, ctx)?,
        timeout: Seconds::compose(args, "timeout", shard, true, ctx)?,
        raw: args.bool("raw").expect("decoded raw"),
      },
      output: Type::string(),
    })
  }

  fn start(c: &ReadCompiled, ctx: &mut impl LeafCtx, _: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let object = Op::new(session_of(ctx, c.session, shard)?);
    let timeout = c.timeout.get(ctx, "timeout", shard, true)?;
    let raw = c.raw;
    Ok(spawn_blocking(move |cancel| {
      let cancelled = || cancel.is_cancelled();
      object
        .shell()
        .read(timeout, raw, &cancelled)
        .map(|text| Var::string(&text))
        .map_err(|m| format!("{shard}: {m}"))
    }))
  }
}

// --- Shell.Write ---

static WRITE_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "newline",
    shard_doc!(
      "Press Enter after the input: the session's line end (`\\n`; `\\r` for `cmd.exe` and PowerShell)."
    ),
    Forms::LITERAL,
    BOOL,
    Requirement::Default(DefaultValue::Bool(false)),
  ),
];

pub struct WriteCompiled {
  session: Binding,
  newline: bool,
}

pub struct Write;

impl AsyncShard for Write {
  type Compiled = WriteCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    "Shell.Write",
    shard_doc!(
      "Writes the input (a String or Bytes) to the session's terminal as it is, and outputs the input."
    ),
    shard_doc!(
      "Raw keystrokes: control characters included (byte 3 is Ctrl-C; a Bytes input carries any byte; input is not line-buffered, so byte 4, Ctrl-D, is no end of input), no Enter unless `newline: true`, and no waiting for output (read it with `Shell.Read` or `Shell.WaitFor`). Waits for a `Shell.Exec` or `Shell.Send` in progress on the session, so it never lands inside one. The next `Shell.Exec` interrupts whatever then runs, unless the prompt came back meanwhile."
    ),
    WRITE_PARAMS,
    InputDesc::Types(&[TypeName::String, TypeName::Bytes]),
    OutputDesc::Passthrough,
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<WriteCompiled>> {
    let shard = Self::DESC.name;
    Ok(Composed {
      compiled: WriteCompiled {
        session: compose_session(args, shard, ctx)?,
        newline: args.bool("newline").expect("decoded newline"),
      },
      output: ctx.input(),
    })
  }

  fn start(c: &WriteCompiled, ctx: &mut impl LeafCtx, input: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let mut data = match input {
      Var::String(text) => text.as_bytes().to_vec(),
      Var::Bytes(bytes) => bytes.to_vec(),
      other => {
        return Err(Error::Activation(format!(
          "{shard}: the input must be a String or Bytes, got {}",
          other.type_of()
        )));
      }
    };
    let newline = c.newline;
    let object = Op::new(session_of(ctx, c.session, shard)?);
    let output = input.clone();
    Ok(spawn_blocking(move |cancel| {
      let session = object.shell();
      if newline {
        data.extend_from_slice(session.dialect().enter());
      }
      session
        .write(&data, &|| cancel.is_cancelled())
        .map(|()| output)
        .map_err(|m| format!("{shard}: {m}"))
    }))
  }
}

// --- Shell.Resize ---

static RESIZE_PARAMS: &[ParamDecl] = &[
  session_param(),
  ParamDecl::new(
    "rows",
    shard_doc!("Terminal rows, 1 to 65535."),
    OPERAND,
    INT,
    Requirement::Required,
  ),
  ParamDecl::new(
    "cols",
    shard_doc!("Terminal columns, 1 to 65535."),
    OPERAND,
    INT,
    Requirement::Required,
  ),
];

pub struct ResizeCompiled {
  session: Binding,
  rows: Operand,
  cols: Operand,
}

pub struct Resize;

impl AsyncShard for Resize {
  type Compiled = ResizeCompiled;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    "Shell.Resize",
    shard_doc!("Sets the session's terminal size, and outputs the input."),
    shard_doc!(
      "Programs in the session see the new size (SIGWINCH), as `stty size` or `tput lines` show."
    ),
    RESIZE_PARAMS,
    InputDesc::Any,
    OutputDesc::Passthrough,
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<ResizeCompiled>> {
    let shard = Self::DESC.name;
    let session = compose_session(args, shard, ctx)?;
    let dim = |name: &str, ctx: &mut ComposeCtx<'_>| -> Result<Operand> {
      let (op, _) = Operand::compose_arg(args, name, shard, ctx)?;
      if let Operand::Const(Var::Int(v)) = &op {
        dimension(*v).map_err(|m| {
          compose_error(
            args,
            shard,
            name,
            "invalid-argument-value",
            format!("{name} {m}"),
          )
        })?;
      }
      Ok(op)
    };
    let rows = dim("rows", ctx)?;
    let cols = dim("cols", ctx)?;
    Ok(Composed {
      compiled: ResizeCompiled {
        session,
        rows,
        cols,
      },
      output: ctx.input(),
    })
  }

  fn start(c: &ResizeCompiled, ctx: &mut impl LeafCtx, input: &Var) -> Result<IoTask> {
    let shard = Self::DESC.name;
    let object = Op::new(session_of(ctx, c.session, shard)?);
    let dim = |op: &Operand, name: &str| match op.get(ctx) {
      Var::Int(v) => dimension(v).map_err(|m| Error::Activation(format!("{shard}: {name} {m}"))),
      other => Err(Error::Activation(format!(
        "{shard}: {name} must be an Int, got {}",
        other.type_of()
      ))),
    };
    let rows = dim(&c.rows, "rows")?;
    let cols = dim(&c.cols, "cols")?;
    let output = input.clone();
    Ok(spawn_blocking(move |_| {
      object
        .shell()
        .resize(rows, cols)
        .map(|()| output)
        .map_err(|m| format!("{shard}: {m}"))
    }))
  }
}

// --- Shell.IsAlive ---

static SESSION_ONLY: &[ParamDecl] = &[session_param()];

pub struct IsAlive;

impl LeafShard for IsAlive {
  type Compiled = Binding;
  type State = ();
  const DESC: ShardDesc = ShardDesc {
    effects: Effects::IO,
    ..desc(
      "Shell.IsAlive",
      shard_doc!("Outputs whether the session's shell still runs."),
      shard_doc!(
        "False once the shell exited (`exit`, killed; also when a process it left behind keeps the terminal open) or the session was closed. Does not wait."
      ),
      SESSION_ONLY,
      InputDesc::Ignored,
      OutputDesc::Fixed(TypeName::Bool),
    )
  };

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Binding>> {
    Ok(Composed {
      compiled: compose_session(args, Self::DESC.name, ctx)?,
      output: Type::bool(),
    })
  }

  fn instantiate(_: &Binding, _: &mut InstanceCtx) -> Result<()> {
    Ok(())
  }

  fn activate(binding: &Binding, _: &mut (), ctx: &mut impl LeafCtx, _: &Var) -> Result<Flow> {
    let object = session_of(ctx, *binding, Self::DESC.name)?;
    Ok(Flow::Next(Var::Bool(shell(&object).is_alive())))
  }
}

// --- Shell.Close ---

pub struct Close;

impl AsyncShard for Close {
  type Compiled = Binding;
  type Op = IoTask;
  const DESC: ShardDesc = desc(
    "Shell.Close",
    shard_doc!("Ends the session's shell and everything it started in its terminal."),
    shard_doc!(
      "On Unix, hangs up the shell's process group (SIGHUP, then SIGKILL if the shell lingers), reaps the shell and releases the terminal; waits for that teardown (it is bounded). An interactive bash or zsh passes the hangup on to its jobs; jobs in process groups of their own that ignore SIGHUP, or that the shell did not start as jobs (`setsid`, `nohup`), may outlive it. Idempotent: closing a closed session does nothing. Afterwards `Shell.IsAlive` outputs false and the other shards fail. Dropping the last reference to a session closes it too, without waiting (the teardown runs in the background)."
    ),
    SESSION_ONLY,
    InputDesc::Ignored,
    OutputDesc::Fixed(TypeName::None),
  );

  fn compose(args: &Args, ctx: &mut ComposeCtx<'_>) -> Result<Composed<Binding>> {
    Ok(Composed {
      compiled: compose_session(args, Self::DESC.name, ctx)?,
      output: Type::none(),
    })
  }

  fn start(binding: &Binding, ctx: &mut impl LeafCtx, _: &Var) -> Result<IoTask> {
    let object = Op::new(session_of(ctx, *binding, Self::DESC.name)?);
    Ok(spawn_blocking(move |_| {
      object.shell().close();
      Ok(Var::None)
    }))
  }
}

pub static OPEN: ShardType = async_type::<Open>();
pub static EXEC: ShardType = async_type::<Exec>();
pub static SEND: ShardType = async_type::<SendInput>();
pub static WAIT_FOR: ShardType = async_type::<WaitFor>();
pub static READ: ShardType = async_type::<Read>();
pub static WRITE: ShardType = async_type::<Write>();
pub static RESIZE: ShardType = async_type::<Resize>();
pub static IS_ALIVE: ShardType = leaf_type::<IsAlive>();
pub static CLOSE: ShardType = async_type::<Close>();
