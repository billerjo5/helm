use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use helm_core::ToolOverrides;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Ffmpeg,
    Ffprobe,
    HandBrake,
    MkvPropEdit,
    MkvMerge,
    CcExtractor,
}

impl ToolKind {
    pub const ALL: [Self; 6] = [
        Self::Ffmpeg,
        Self::Ffprobe,
        Self::HandBrake,
        Self::MkvPropEdit,
        Self::MkvMerge,
        Self::CcExtractor,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
            Self::HandBrake => "handbrake",
            Self::MkvPropEdit => "mkvpropedit",
            Self::MkvMerge => "mkvmerge",
            Self::CcExtractor => "ccextractor",
        }
    }

    pub fn default_binary(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
            Self::HandBrake => "HandBrakeCLI",
            Self::MkvPropEdit => "mkvpropedit",
            Self::MkvMerge => "mkvmerge",
            Self::CcExtractor => "ccextractor",
        }
    }

    pub fn env_var(self) -> &'static str {
        match self {
            Self::Ffmpeg => "HELM_FFMPEG_PATH",
            Self::Ffprobe => "HELM_FFPROBE_PATH",
            Self::HandBrake => "HELM_HANDBRAKE_PATH",
            Self::MkvPropEdit => "HELM_MKVPROPEDIT_PATH",
            Self::MkvMerge => "HELM_MKVMERGE_PATH",
            Self::CcExtractor => "HELM_CCEXTRACTOR_PATH",
        }
    }
}

fn override_store() -> &'static RwLock<ToolOverrides> {
    static STORE: OnceLock<RwLock<ToolOverrides>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(ToolOverrides::default()))
}

pub fn set_tool_overrides(overrides: ToolOverrides) {
    if let Ok(mut guard) = override_store().write() {
        *guard = overrides;
    }
}

pub fn get_tool_overrides() -> ToolOverrides {
    override_store()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn tool_overrides_from_env() -> ToolOverrides {
    let read_env = |key: &str| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    ToolOverrides {
        ffmpeg: read_env(ToolKind::Ffmpeg.env_var()),
        ffprobe: read_env(ToolKind::Ffprobe.env_var()),
        handbrake: read_env(ToolKind::HandBrake.env_var()),
        mkvpropedit: read_env(ToolKind::MkvPropEdit.env_var()),
        mkvmerge: read_env(ToolKind::MkvMerge.env_var()),
        ccextractor: read_env(ToolKind::CcExtractor.env_var()),
    }
}

pub fn resolve_tool_with_overrides(kind: ToolKind, overrides: &ToolOverrides) -> String {
    let configured = match kind {
        ToolKind::Ffmpeg => overrides.ffmpeg.as_deref(),
        ToolKind::Ffprobe => overrides.ffprobe.as_deref(),
        ToolKind::HandBrake => overrides.handbrake.as_deref(),
        ToolKind::MkvPropEdit => overrides.mkvpropedit.as_deref(),
        ToolKind::MkvMerge => overrides.mkvmerge.as_deref(),
        ToolKind::CcExtractor => overrides.ccextractor.as_deref(),
    };
    if let Some(val) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return val.to_string();
    }
    if let Ok(env_val) = std::env::var(kind.env_var()) {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    kind.default_binary().to_string()
}

pub fn resolve_tool(kind: ToolKind) -> String {
    let overrides = get_tool_overrides();
    resolve_tool_with_overrides(kind, &overrides)
}

pub fn resolve_tool_by_name(name: &str) -> String {
    match name {
        "ffmpeg" => resolve_tool(ToolKind::Ffmpeg),
        "ffprobe" => resolve_tool(ToolKind::Ffprobe),
        "HandBrakeCLI" | "handbrake" => resolve_tool(ToolKind::HandBrake),
        "mkvpropedit" => resolve_tool(ToolKind::MkvPropEdit),
        "mkvmerge" => resolve_tool(ToolKind::MkvMerge),
        "ccextractor" => resolve_tool(ToolKind::CcExtractor),
        other => other.to_string(),
    }
}

/// Resolve an executable name or explicit path to a concrete filesystem path if available.
pub fn locate_executable(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.components().count() > 1 || path.is_absolute() {
        if path.is_file() {
            return Some(
                path.canonicalize()
                    .unwrap_or_else(|_| path.to_path_buf())
                    .to_string_lossy()
                    .to_string(),
            );
        }
        return None;
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(trimmed);
        if candidate.is_file() {
            return Some(
                candidate
                    .canonicalize()
                    .unwrap_or(candidate)
                    .to_string_lossy()
                    .to_string(),
            );
        }
        #[cfg(windows)]
        {
            let with_exe: PathBuf = dir.join(format!("{trimmed}.exe"));
            if with_exe.is_file() {
                return Some(
                    with_exe
                        .canonicalize()
                        .unwrap_or(with_exe)
                        .to_string_lossy()
                        .to_string(),
                );
            }
        }
    }
    let _ = PathBuf::new();
    None
}

pub fn resolved_tool_paths(overrides: &ToolOverrides) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for kind in ToolKind::ALL {
        let spec = resolve_tool_with_overrides(kind, overrides);
        if let Some(found) = locate_executable(&spec) {
            map.insert(kind.key().to_string(), found);
        } else if Path::new(&spec).components().count() > 1 || Path::new(&spec).is_absolute() {
            // Preserve explicit configured path even if currently missing so diagnostics show it
            map.insert(kind.key().to_string(), spec);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_overrides_take_precedence_over_defaults() {
        let overrides = ToolOverrides {
            ffmpeg: Some("/opt/custom/bin/ffmpeg".into()),
            ffprobe: Some("/opt/custom/bin/ffprobe".into()),
            handbrake: Some("/opt/custom/bin/HandBrakeCLI".into()),
            mkvpropedit: Some("/opt/custom/bin/mkvpropedit".into()),
            ccextractor: Some("/opt/custom/bin/ccextractor".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_tool_with_overrides(ToolKind::Ffmpeg, &overrides),
            "/opt/custom/bin/ffmpeg"
        );
        assert_eq!(
            resolve_tool_with_overrides(ToolKind::Ffprobe, &overrides),
            "/opt/custom/bin/ffprobe"
        );
        assert_eq!(
            resolve_tool_with_overrides(ToolKind::HandBrake, &overrides),
            "/opt/custom/bin/HandBrakeCLI"
        );
        assert_eq!(
            resolve_tool_with_overrides(ToolKind::MkvPropEdit, &overrides),
            "/opt/custom/bin/mkvpropedit"
        );
        assert_eq!(
            resolve_tool_with_overrides(ToolKind::CcExtractor, &overrides),
            "/opt/custom/bin/ccextractor"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn detect_capabilities_honors_custom_tool_wrappers_outside_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let make_wrapper = |name: &str, banner: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\necho '{banner}'\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        let ff = make_wrapper("custom-ffmpeg", "ffmpeg version 7.1-custom-test");
        let fp = make_wrapper("custom-ffprobe", "ffprobe version 7.1-custom-test");
        let hb = make_wrapper("custom-hb", "HandBrake 1.9.0-custom-test");
        let mkv = make_wrapper("custom-mkvpropedit", "mkvpropedit v88.0-custom-test");
        let cc = make_wrapper("custom-ccextractor", "CCExtractor 0.94-custom-test");

        let overrides = ToolOverrides {
            ffmpeg: Some(ff.to_string_lossy().to_string()),
            ffprobe: Some(fp.to_string_lossy().to_string()),
            handbrake: Some(hb.to_string_lossy().to_string()),
            mkvpropedit: Some(mkv.to_string_lossy().to_string()),
            ccextractor: Some(cc.to_string_lossy().to_string()),
            ..Default::default()
        };

        let caps = crate::capabilities::detect_capabilities_with_overrides(&overrides).await;
        assert_eq!(
            caps.ffmpeg_version.as_deref(),
            Some("ffmpeg version 7.1-custom-test")
        );
        assert_eq!(
            caps.ffprobe_version.as_deref(),
            Some("ffprobe version 7.1-custom-test")
        );
        assert_eq!(
            caps.handbrake_version.as_deref(),
            Some("HandBrake 1.9.0-custom-test")
        );
        assert_eq!(
            caps.mkvpropedit_version.as_deref(),
            Some("mkvpropedit v88.0-custom-test")
        );
        assert_eq!(
            caps.ccextractor_version.as_deref(),
            Some("CCExtractor 0.94-custom-test")
        );
        assert_eq!(
            caps.tool_paths.get("ffmpeg").map(String::as_str),
            Some(ff.canonicalize().unwrap().to_string_lossy().as_ref())
        );
        assert_eq!(
            caps.tool_paths.get("ccextractor").map(String::as_str),
            Some(cc.canonicalize().unwrap().to_string_lossy().as_ref())
        );
    }
}
