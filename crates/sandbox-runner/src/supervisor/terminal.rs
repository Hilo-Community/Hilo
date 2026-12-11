//! Interactive login processes use the same prepared OS sandbox, with a private PTY.
use super::{ChildInput, ChildOutput};
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalExit {
    pub code: Option<i32>,
    pub success: bool,
}

pub trait SandboxedTerminal: Send {
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()>;
    fn id(&self) -> u32;
    fn take_stdin(&mut self) -> Option<ChildInput>;
    fn take_stdout(&mut self) -> Option<ChildOutput>;
    fn try_wait(&mut self) -> io::Result<Option<TerminalExit>>;
    fn kill(&mut self);
}

#[cfg(unix)]
mod native {
    use super::super::{
        timer::LifetimeTimer,
        unix::{kill_process_group, OrphanWatchdog},
        FinishHook, TmpDir,
    };
    use super::*;
    use crate::{engine::Launch, error::SandboxError};
    use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtyPair, PtySize};
    use std::{
        path::PathBuf,
        sync::{atomic::AtomicBool, Arc},
        time::Duration,
    };

    pub(crate) struct PreparedPty {
        pair: PtyPair,
        pub device: PathBuf,
    }
    impl PreparedPty {
        pub(crate) fn open() -> Result<Self, SandboxError> {
            let pair = native_pty_system()
                .openpty(PtySize {
                    rows: 30,
                    cols: 100,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(pty_error)?;
            let device = pair.master.tty_name().ok_or_else(|| {
                SandboxError::unavailable("the private terminal has no device path")
            })?;
            Ok(Self { pair, device })
        }
        pub(crate) fn spawn(
            self,
            launch: Launch,
            tmp: TmpDir,
            lifetime: Duration,
            on_finish: FinishHook,
        ) -> Result<Box<dyn SandboxedTerminal>, SandboxError> {
            #[cfg(not(target_os = "linux"))]
            let Launch::Command(command) = launch;
            #[cfg(target_os = "linux")]
            let Launch::Command(command) = launch
            else {
                return Err(SandboxError::unavailable(
                    "Linux sandbox PTY is unavailable",
                ));
            };
            let mut builder = CommandBuilder::new(command.get_program());
            builder.args(command.get_args());
            builder.env_clear();
            for (key, value) in command.get_envs() {
                if let Some(value) = value {
                    builder.env(key, value);
                }
            }
            builder.cwd(
                command.get_current_dir().ok_or_else(|| {
                    SandboxError::InvalidSpec("terminal sandbox has no cwd".into())
                })?,
            );
            let stdout = self.pair.master.try_clone_reader().map_err(pty_error)?;
            let stdin = self.pair.master.take_writer().map_err(pty_error)?;
            let mut child = self.pair.slave.spawn_command(builder).map_err(pty_error)?;
            drop(self.pair.slave);
            let Some(pid) = child.process_id() else {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SandboxError::unavailable(
                    "terminal process has no id for supervision",
                ));
            };
            let mut terminal = PtyTerminal {
                child,
                pid,
                _master: self.pair.master,
                stdin: Some(stdin),
                stdout: Some(stdout),
                watchdog: None,
                timer: None,
                finished: false,
                on_finish: Some(on_finish),
                _tmp: tmp,
            };
            // Drop kills the process if either supervision step fails.
            terminal.watchdog = Some(OrphanWatchdog::start(pid)?);
            terminal.timer = Some(LifetimeTimer::start(
                move || {
                    kill_process_group(pid);
                },
                lifetime,
                Arc::new(AtomicBool::new(false)),
            ));
            Ok(Box::new(terminal))
        }
    }
    fn pty_error(error: impl std::fmt::Display) -> SandboxError {
        SandboxError::Io(io::Error::other(error.to_string()))
    }

    struct PtyTerminal {
        child: Box<dyn Child + Send + Sync>,
        pid: u32,
        _master: Box<dyn MasterPty + Send>,
        stdin: Option<ChildInput>,
        stdout: Option<ChildOutput>,
        watchdog: Option<OrphanWatchdog>,
        timer: Option<LifetimeTimer>,
        finished: bool,
        on_finish: Option<FinishHook>,
        _tmp: TmpDir,
    }
    impl PtyTerminal {
        fn finish(&mut self) {
            if self.finished {
                return;
            }
            self.finished = true;
            if let Some(timer) = self.timer.take() {
                timer.stop();
            }
            kill_process_group(self.pid);
            if let Some(watchdog) = self.watchdog.take() {
                watchdog.stop();
            }
            if let Some(hook) = self.on_finish.take() {
                (hook.0)();
            }
        }
    }
    impl SandboxedTerminal for PtyTerminal {
        fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
            self._master
                .resize(PtySize {
                    cols,
                    rows,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| io::Error::other(e.to_string()))
        }
        fn id(&self) -> u32 {
            self.pid
        }
        fn take_stdin(&mut self) -> Option<ChildInput> {
            self.stdin.take()
        }
        fn take_stdout(&mut self) -> Option<ChildOutput> {
            self.stdout.take()
        }
        fn try_wait(&mut self) -> io::Result<Option<TerminalExit>> {
            let status = self.child.try_wait()?;
            if status.is_some() {
                self.finish();
            }
            Ok(status.map(|status| TerminalExit {
                code: if status.signal().is_some() {
                    None
                } else {
                    i32::try_from(status.exit_code()).ok()
                },
                success: status.success(),
            }))
        }
        fn kill(&mut self) {
            if self.finished {
                return;
            }
            if !kill_process_group(self.pid) {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
            self.finish();
        }
    }
    impl Drop for PtyTerminal {
        fn drop(&mut self) {
            self.kill();
        }
    }
}
#[cfg(unix)]
pub(crate) use native::PreparedPty;

#[cfg(windows)]
mod native {
    use super::super::{timer::LifetimeTimer, FinishHook, TmpDir};
    use super::*;
    use crate::{
        audit::{AuditSink, SecurityAuditEvent, SecurityEventKind},
        engine::Launch,
        error::SandboxError,
    };
    use sandbox_windows::{spawn_conpty, ConPtySize, Process, PseudoConsole};
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        thread,
        time::Duration,
    };

    /// Maximum wait on `ClosePseudoConsole` during forced `kill()` when the caller extracted
    /// `stdout` and paused reading while the `ConPTY` output pipe was full.
    const CLOSE_PTY_GRACE: Duration = Duration::from_millis(200);

    pub(crate) fn spawn_windows_terminal(
        launch: Launch,
        tmp: TmpDir,
        lifetime: Duration,
        program_display: String,
        audit: Arc<dyn AuditSink>,
        on_finish: FinishHook,
    ) -> Result<Box<dyn SandboxedTerminal>, SandboxError> {
        let config = match launch {
            Launch::AppContainer(config) => config,
            Launch::Command(_) => {
                return Err(SandboxError::unavailable(
                    "a wrapped command cannot be isolated on Windows; interactive login must use AppContainer + ConPTY",
                ));
            }
        };
        let spawned = spawn_conpty(&config, ConPtySize::default()).map_err(SandboxError::Spawn)?;
        let timed_out = Arc::new(AtomicBool::new(false));
        let killer = spawned.process.killer();
        let timer_pty = Arc::clone(&spawned.pty);
        let timer_flag = Arc::clone(&timed_out);
        let timer = LifetimeTimer::start(
            move || {
                killer.kill();
                close_pty_bounded(timer_pty);
                audit.record(SecurityAuditEvent::new(
                    SecurityEventKind::WallTimeoutKilled,
                    format!("{program_display} interactive login exceeded {lifetime:?}"),
                ));
            },
            lifetime,
            timer_flag,
        );
        Ok(Box::new(ConPtyTerminal {
            process: spawned.process,
            pty: spawned.pty,
            stdin: Some(Box::new(spawned.stdin) as ChildInput),
            stdout: Some(Box::new(spawned.stdout) as ChildOutput),
            timer: Some(timer),
            timed_out,
            finished: false,
            on_finish: Some(on_finish),
            _tmp: tmp,
        }))
    }

    fn close_pty_bounded(pty: Arc<PseudoConsole>) {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            pty.close();
            let _ = done_tx.send(());
        });
        let _ = done_rx.recv_timeout(CLOSE_PTY_GRACE);
    }

    struct ConPtyTerminal {
        process: Process,
        pty: Arc<PseudoConsole>,
        stdin: Option<ChildInput>,
        stdout: Option<ChildOutput>,
        timer: Option<LifetimeTimer>,
        timed_out: Arc<AtomicBool>,
        finished: bool,
        on_finish: Option<FinishHook>,
        /// Declared last: purged only after the JobObject tree, ConPTY and ACL grants are torn down.
        _tmp: TmpDir,
    }

    impl ConPtyTerminal {
        fn finish_after_exit(&mut self) {
            if self.finished {
                return;
            }
            self.finished = true;
            if let Some(timer) = self.timer.take() {
                timer.stop();
            }
            self.stdin.take();
            let stdout_was_untaken = self.stdout.take().is_some();
            if stdout_was_untaken {
                self.pty.close();
            } else {
                close_pty_bounded(Arc::clone(&self.pty));
            }
            self.process.kill_tree();
            if let Some(hook) = self.on_finish.take() {
                (hook.0)();
            }
        }
    }

    impl SandboxedTerminal for ConPtyTerminal {
        fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
            self.pty.resize(ConPtySize { cols, rows })
        }

        fn id(&self) -> u32 {
            self.process.id()
        }

        fn take_stdin(&mut self) -> Option<ChildInput> {
            self.stdin.take()
        }

        fn take_stdout(&mut self) -> Option<ChildOutput> {
            self.stdout.take()
        }

        fn try_wait(&mut self) -> io::Result<Option<TerminalExit>> {
            let status = self.process.try_wait()?;
            let Some(raw_code) = status else {
                return Ok(None);
            };
            self.finish_after_exit();
            if self.timed_out.load(Ordering::SeqCst) {
                Ok(Some(TerminalExit {
                    code: None,
                    success: false,
                }))
            } else {
                Ok(Some(TerminalExit {
                    code: i32::try_from(raw_code).ok(),
                    success: raw_code == 0,
                }))
            }
        }

        fn kill(&mut self) {
            if self.finished {
                return;
            }
            self.finished = true;
            if let Some(timer) = self.timer.take() {
                timer.stop();
            }
            self.process.kill_tree();
            self.stdin.take();
            let stdout_was_untaken = self.stdout.take().is_some();
            if stdout_was_untaken {
                self.pty.close();
            } else {
                close_pty_bounded(Arc::clone(&self.pty));
            }
            if let Some(hook) = self.on_finish.take() {
                (hook.0)();
            }
        }
    }

    impl Drop for ConPtyTerminal {
        fn drop(&mut self) {
            self.kill();
        }
    }
}
#[cfg(windows)]
pub(crate) use native::spawn_windows_terminal;
