use helm_core::WorkerLimits;
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::process::{Child, Command};

/// Per-process sleep request. The OS helper exits on dropped stdin or session teardown.
#[derive(Default)]
pub(crate) struct Inhibitor {
    helper: Option<Child>,
    active_at: Option<Instant>,
    failed: Option<(Instant, String)>,
}

impl Inhibitor {
    pub fn tick(&mut self, limits: &WorkerLimits, busy: bool) -> String {
        if busy {
            self.active_at = Some(Instant::now());
        }
        let grace = self
            .active_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(limits.awake_grace_secs.min(86400)));
        let wanted = limits.awake_connected || (limits.awake_working && (busy || grace));
        if !wanted {
            self.helper.take();
            self.failed = None;
            return "idle".into();
        }
        if let Some(child) = &mut self.helper {
            let error = match child.try_wait() {
                Ok(None) => {
                    return if busy || limits.awake_connected {
                        "active".into()
                    } else {
                        "grace".into()
                    }
                }
                Ok(Some(exit)) => format!(
                    "Sleep helper exited ({exit}). Check system power policy and service access."
                ),
                Err(e) => format!("Cannot check sleep helper: {e}"),
            };
            self.failed = Some((Instant::now(), error));
            self.helper = None;
        }
        if let Some((at, reason)) = &self.failed {
            if at.elapsed() < Duration::from_secs(60) {
                return reason.clone();
            }
        }
        self.failed = None;
        match launch() {
            Ok(helper) => {
                self.helper = Some(helper);
                "starting".into()
            }
            Err(e) => {
                let reason = format!("Cannot inhibit sleep: {e}");
                self.failed = Some((Instant::now(), reason.clone()));
                reason
            }
        }
    }
}

fn launch() -> std::io::Result<Child> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("caffeinate");
        c.args(["-i", "/bin/cat"]);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NonInteractive","-NoProfile","-Command",r#"Add-Type -TypeDefinition 'using System.Runtime.InteropServices; public class Power { [DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint state); }'; if (![Power]::SetThreadExecutionState(2147483649)) { exit 1 }; [Console]::In.ReadToEnd()"#]);
        c
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("systemd-inhibit");
        c.args([
            "--what=sleep",
            "--who=Helm",
            "--why=Worker processing media",
            "--mode=block",
            "/bin/cat",
        ]);
        c
    };
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

#[test]
fn helper_failure_is_visible_and_bounded() {
    let mut power = Inhibitor {
        failed: Some((Instant::now(), "unavailable".into())),
        ..Default::default()
    };
    let limits = WorkerLimits {
        awake_working: true,
        awake_grace_secs: 60,
        ..Default::default()
    };
    assert_eq!(power.tick(&limits, true), "unavailable");
    assert_eq!(power.tick(&limits, false), "unavailable");
    assert_eq!(power.tick(&WorkerLimits::default(), false), "idle");
}
