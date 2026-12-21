//! Process-wide default for subsequently spawned media tools.
use std::sync::atomic::{AtomicU8, Ordering};
use tokio::process::Command;

static PRIORITY: AtomicU8 = AtomicU8::new(0);

pub fn set_media_priority(priority: u8) {
    PRIORITY.store(priority.min(2), Ordering::Relaxed);
}

pub fn media_priority() -> u8 {
    PRIORITY.load(Ordering::Relaxed)
}

pub(crate) fn media_command(binary: &str) -> Command {
    let resolved = crate::tools::resolve_tool_by_name(binary);
    command(&resolved, media_priority())
}

fn command(binary: &str, level: u8) -> Command {
    #[cfg(unix)]
    if level > 0 {
        let mut cmd = Command::new("nice");
        cmd.args(["-n", if level == 1 { "5" } else { "15" }, binary]);
        return cmd;
    }
    #[cfg(windows)]
    if level > 0 {
        let mut cmd = Command::new(binary);
        cmd.creation_flags(if level == 1 { 0x4000 } else { 0x40 });
        return cmd;
    }
    Command::new(binary)
}

#[cfg(all(test, unix))]
#[test]
fn priority_is_applied_without_shell_interpolation() {
    assert_eq!(command("ffmpeg", 0).as_std().get_program(), "ffmpeg");
    let lowered = command("HandBrakeCLI", 2);
    assert_eq!(lowered.as_std().get_program(), "nice");
    assert_eq!(
        lowered.as_std().get_args().collect::<Vec<_>>(),
        ["-n", "15", "HandBrakeCLI"]
    );
}
