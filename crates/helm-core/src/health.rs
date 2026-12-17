use serde::{Deserialize, Serialize};

use crate::models::{HealthCheckMode, Library};

fn default_true() -> bool {
    true
}

/// Engine used for quick container/header health scans (independent of transcode engine).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickHealthEngine {
    #[default]
    Ffprobe,
    Handbrake,
}

impl QuickHealthEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ffprobe => "ffprobe",
            Self::Handbrake => "handbrake",
        }
    }

    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ffprobe" => Ok(Self::Ffprobe),
            "handbrake" | "handbrakecli" => Ok(Self::Handbrake),
            other => Err(format!(
                "Invalid quick health engine '{other}' (expected ffprobe or handbrake)"
            )),
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(Self::Ffprobe)
    }
}

/// Hardware decode backend selection for thorough GPU health checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthHwBackend {
    #[default]
    Auto,
    Cuda,
    Qsv,
    Vaapi,
    D3d11va,
    Videotoolbox,
    Rkmpp,
}

impl HealthHwBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cuda => "cuda",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
            Self::D3d11va => "d3d11va",
            Self::Videotoolbox => "videotoolbox",
            Self::Rkmpp => "rkmpp",
        }
    }

    pub fn as_ffmpeg_hwaccel(&self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Cuda => Some("cuda"),
            Self::Qsv => Some("qsv"),
            Self::Vaapi => Some("vaapi"),
            Self::D3d11va => Some("d3d11va"),
            Self::Videotoolbox => Some("videotoolbox"),
            Self::Rkmpp => Some("rkmpp"),
        }
    }

    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "cuda" | "nvdec" | "cuvid" => Ok(Self::Cuda),
            "qsv" => Ok(Self::Qsv),
            "vaapi" => Ok(Self::Vaapi),
            "d3d11va" | "amf" => Ok(Self::D3d11va),
            "videotoolbox" => Ok(Self::Videotoolbox),
            "rkmpp" | "rockchip" => Ok(Self::Rkmpp),
            other => Err(format!(
                "Invalid hardware decode backend '{other}' (expected auto, cuda, qsv, vaapi, d3d11va, videotoolbox, or rkmpp)"
            )),
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_str_strict(s).unwrap_or(Self::Auto)
    }
}

/// Structured library health-check policy controlling enabled scan types, quick engine,
/// CPU/GPU worker eligibility, and hardware decode CPU fallback behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckPolicy {
    /// Master switch for library health checks. When `true`, at least one of
    /// `quick_enabled` or `thorough_enabled` must be enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Run quick header/container/stream validation.
    #[serde(default = "default_true")]
    pub quick_enabled: bool,
    /// Run thorough full-frame FFmpeg decode validation.
    #[serde(default)]
    pub thorough_enabled: bool,
    /// Engine for quick scans (`ffprobe` or `handbrake`), independent of transcode engine.
    #[serde(default)]
    pub quick_engine: QuickHealthEngine,
    /// Allow CPU health worker slots to claim health checks for this library.
    #[serde(default = "default_true")]
    pub allow_cpu_workers: bool,
    /// Allow GPU health worker slots to claim thorough health checks for this library.
    #[serde(default)]
    pub allow_gpu_workers: bool,
    /// Allow falling back to CPU thorough decode when GPU hardware decode fails operationally
    /// or cannot engage hardware decoding. When `false`, CPU fallback is refused.
    #[serde(default = "default_true")]
    pub gpu_fallback_to_cpu: bool,
}

impl Default for HealthCheckPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            quick_enabled: true,
            thorough_enabled: false,
            quick_engine: QuickHealthEngine::Ffprobe,
            allow_cpu_workers: true,
            allow_gpu_workers: false,
            gpu_fallback_to_cpu: true,
        }
    }
}

impl HealthCheckPolicy {
    /// Construct a policy matching legacy `(health_check_mode, health_check_gpu)` fields.
    pub fn from_legacy(mode: HealthCheckMode, health_check_gpu: bool) -> Self {
        match mode {
            HealthCheckMode::Off => Self {
                enabled: false,
                quick_enabled: false,
                thorough_enabled: false,
                quick_engine: QuickHealthEngine::Ffprobe,
                allow_cpu_workers: true,
                allow_gpu_workers: false,
                gpu_fallback_to_cpu: true,
            },
            HealthCheckMode::Quick => Self {
                enabled: true,
                quick_enabled: true,
                thorough_enabled: false,
                quick_engine: QuickHealthEngine::Ffprobe,
                allow_cpu_workers: true,
                allow_gpu_workers: false,
                gpu_fallback_to_cpu: true,
            },
            HealthCheckMode::Thorough => Self {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                quick_engine: QuickHealthEngine::Ffprobe,
                allow_cpu_workers: !health_check_gpu,
                allow_gpu_workers: health_check_gpu,
                gpu_fallback_to_cpu: true,
            },
            HealthCheckMode::Both => Self {
                enabled: true,
                quick_enabled: true,
                thorough_enabled: true,
                quick_engine: QuickHealthEngine::Ffprobe,
                allow_cpu_workers: !health_check_gpu,
                allow_gpu_workers: health_check_gpu,
                gpu_fallback_to_cpu: true,
            },
        }
    }

    pub fn effective_mode(&self) -> HealthCheckMode {
        if !self.enabled {
            return HealthCheckMode::Off;
        }
        HealthCheckMode::from_checks(self.quick_enabled, self.thorough_enabled)
    }

    pub fn effective_gpu(&self) -> bool {
        self.enabled && self.thorough_enabled && self.allow_gpu_workers
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if !self.quick_enabled && !self.thorough_enabled {
            return Err(
                "At least one health check type (Quick or Thorough) must remain enabled while health checks are active"
                    .to_string(),
            );
        }
        if !self.allow_cpu_workers && !self.allow_gpu_workers {
            return Err(
                "At least one health worker class (CPU or GPU) must be eligible while health checks are active"
                    .to_string(),
            );
        }
        if self.quick_enabled && !self.thorough_enabled && !self.allow_cpu_workers {
            return Err(
                "Quick-only health checks require CPU health worker eligibility".to_string(),
            );
        }
        Ok(())
    }

    /// Apply legacy `health_check_mode` / `health_check_gpu` patches while preserving
    /// extended settings (`quick_engine`, `gpu_fallback_to_cpu`) when not overridden.
    pub fn apply_legacy_patch(
        &mut self,
        mode: Option<HealthCheckMode>,
        health_check_gpu: Option<bool>,
    ) {
        if let Some(m) = mode {
            match m {
                HealthCheckMode::Off => {
                    self.enabled = false;
                    self.quick_enabled = false;
                    self.thorough_enabled = false;
                }
                HealthCheckMode::Quick => {
                    self.enabled = true;
                    self.quick_enabled = true;
                    self.thorough_enabled = false;
                    self.allow_cpu_workers = true;
                    self.allow_gpu_workers = false;
                }
                HealthCheckMode::Thorough => {
                    self.enabled = true;
                    self.quick_enabled = false;
                    self.thorough_enabled = true;
                }
                HealthCheckMode::Both => {
                    self.enabled = true;
                    self.quick_enabled = true;
                    self.thorough_enabled = true;
                }
            }
        }
        if let Some(gpu) = health_check_gpu {
            if self.thorough_enabled {
                self.allow_gpu_workers = gpu;
                self.allow_cpu_workers = !gpu;
            } else {
                self.allow_gpu_workers = false;
                self.allow_cpu_workers = true;
            }
        }
    }
}

impl Library {
    /// Return the resolved health-check policy for this library, falling back to legacy
    /// `health_check_mode` and `health_check_gpu` fields when `health_check_policy` is absent.
    pub fn effective_health_policy(&self) -> HealthCheckPolicy {
        self.health_check_policy.clone().unwrap_or_else(|| {
            HealthCheckPolicy::from_legacy(self.health_check_mode, self.health_check_gpu)
        })
    }
}

/// Per-node overrides for thorough health-check FFmpeg options and hardware decode selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeHealthCheckConfig {
    /// Extra FFmpeg input options injected before `-i` ONLY during CPU thorough health checks.
    #[serde(default)]
    pub cpu_input_args: Vec<String>,
    /// Extra FFmpeg output options injected after `-i` (before `-f null -`) ONLY during CPU thorough health checks.
    #[serde(default)]
    pub cpu_output_args: Vec<String>,
    /// Extra FFmpeg input options injected before `-i` ONLY during GPU thorough health checks.
    #[serde(default)]
    pub gpu_input_args: Vec<String>,
    /// Extra FFmpeg output options injected after `-i` (before `-f null -`) ONLY during GPU thorough health checks.
    #[serde(default)]
    pub gpu_output_args: Vec<String>,
    /// Optional explicit VAAPI DRM render device path (e.g. `/dev/dri/renderD128`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vaapi_device: Option<String>,
    /// Optional explicit hardware decode backend override (defaults to `auto`).
    #[serde(default)]
    pub hwaccel_backend: HealthHwBackend,
}

const MAX_HEALTH_ARGS_PER_SLOT: usize = 64;
const MAX_HEALTH_ARG_LEN: usize = 256;

fn validate_arg_list(label: &str, args: &mut Vec<String>) -> Result<(), String> {
    let mut cleaned = Vec::with_capacity(args.len());
    for raw in args.iter() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_HEALTH_ARG_LEN {
            return Err(format!(
                "{label} argument exceeds maximum length of {MAX_HEALTH_ARG_LEN} bytes"
            ));
        }
        if trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
            return Err(format!(
                "{label} arguments must not contain NUL or newline characters"
            ));
        }
        cleaned.push(trimmed.to_string());
    }
    if cleaned.len() > MAX_HEALTH_ARGS_PER_SLOT {
        return Err(format!(
            "{label} accepts at most {MAX_HEALTH_ARGS_PER_SLOT} arguments"
        ));
    }
    crate::validate_encoder_args(&cleaned, &[])?;
    *args = cleaned;
    Ok(())
}

impl NodeHealthCheckConfig {
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        validate_arg_list("CPU thorough input options", &mut self.cpu_input_args)?;
        validate_arg_list("CPU thorough output options", &mut self.cpu_output_args)?;
        validate_arg_list("GPU thorough input options", &mut self.gpu_input_args)?;
        validate_arg_list("GPU thorough output options", &mut self.gpu_output_args)?;

        if let Some(dev) = self.vaapi_device.take() {
            let trimmed = dev.trim();
            if !trimmed.is_empty() {
                if trimmed.len() > MAX_HEALTH_ARG_LEN {
                    return Err(format!(
                        "VAAPI device path exceeds maximum length of {MAX_HEALTH_ARG_LEN} bytes"
                    ));
                }
                if trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
                    || trimmed.contains("..")
                {
                    return Err("VAAPI device path contains invalid characters".to_string());
                }
                self.vaapi_device = Some(trimmed.to_string());
            }
        }
        Ok(())
    }
}

/// Split a shell-like CLI option string into arguments (supports single/double quotes and `\` escapes).
pub fn split_health_cli_args(raw: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut token_started = false;

    for ch in raw.chars() {
        if escape {
            current.push(ch);
            escape = false;
            token_started = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            token_started = true;
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escape = true,
                _ => current.push(ch),
            }
            token_started = true;
            continue;
        }
        match ch {
            '\\' => {
                escape = true;
                token_started = true;
            }
            '\'' => {
                in_single = true;
                token_started = true;
            }
            '"' => {
                in_double = true;
                token_started = true;
            }
            c if c.is_whitespace() => {
                if token_started {
                    args.push(std::mem::take(&mut current));
                    token_started = false;
                }
            }
            _ => {
                current.push(ch);
                token_started = true;
            }
        }
    }

    if escape || in_single || in_double {
        return Err("Unterminated quote or escape in health check options".to_string());
    }
    if token_started {
        args.push(current);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_policy_prevents_empty_check_selection_when_enabled() {
        let mut policy = HealthCheckPolicy {
            enabled: true,
            quick_enabled: true,
            thorough_enabled: true,
            ..Default::default()
        };
        assert_eq!(policy.effective_mode(), HealthCheckMode::Both);
        assert!(policy.validate().is_ok());

        policy.quick_enabled = false;
        assert_eq!(policy.effective_mode(), HealthCheckMode::Thorough);
        assert!(policy.validate().is_ok());

        policy.thorough_enabled = false;
        assert!(policy.validate().is_err());

        policy.enabled = false;
        assert_eq!(policy.effective_mode(), HealthCheckMode::Off);
        assert!(policy.validate().is_ok());
    }

    #[test]
    fn health_policy_supports_cpu_and_gpu_worker_eligibility_combinations() {
        let both = HealthCheckPolicy {
            enabled: true,
            quick_enabled: false,
            thorough_enabled: true,
            allow_cpu_workers: true,
            allow_gpu_workers: true,
            gpu_fallback_to_cpu: false,
            ..Default::default()
        };
        assert!(both.validate().is_ok());
        assert!(both.effective_gpu());

        let neither = HealthCheckPolicy {
            enabled: true,
            quick_enabled: false,
            thorough_enabled: true,
            allow_cpu_workers: false,
            allow_gpu_workers: false,
            ..Default::default()
        };
        assert!(neither.validate().is_err());

        let quick_gpu_only = HealthCheckPolicy {
            enabled: true,
            quick_enabled: true,
            thorough_enabled: false,
            allow_cpu_workers: false,
            allow_gpu_workers: true,
            ..Default::default()
        };
        assert!(quick_gpu_only.validate().is_err());
    }

    #[test]
    fn legacy_policy_reconciliation_preserves_gpu_only_behavior() {
        let legacy_gpu = HealthCheckPolicy::from_legacy(HealthCheckMode::Thorough, true);
        assert!(legacy_gpu.enabled);
        assert!(!legacy_gpu.quick_enabled);
        assert!(legacy_gpu.thorough_enabled);
        assert!(!legacy_gpu.allow_cpu_workers);
        assert!(legacy_gpu.allow_gpu_workers);
        assert!(legacy_gpu.gpu_fallback_to_cpu);

        let legacy_cpu = HealthCheckPolicy::from_legacy(HealthCheckMode::Thorough, false);
        assert!(legacy_cpu.allow_cpu_workers);
        assert!(!legacy_cpu.allow_gpu_workers);
    }

    #[test]
    fn node_health_config_validation_and_cli_splitting() {
        let args = split_health_cli_args(r#"-err_detect "crccheck+bitstream" -threads 2"#).unwrap();
        assert_eq!(
            args,
            vec!["-err_detect", "crccheck+bitstream", "-threads", "2"]
        );
        assert!(split_health_cli_args(r#"-err_detect "unterminated"#).is_err());

        let mut cfg = NodeHealthCheckConfig {
            cpu_input_args: vec![" -threads ".into(), "".into(), "2".into()],
            vaapi_device: Some(" /dev/dri/renderD128 ".into()),
            ..Default::default()
        };
        cfg.validate_and_normalize().unwrap();
        assert_eq!(cfg.cpu_input_args, vec!["-threads", "2"]);
        assert_eq!(cfg.vaapi_device.as_deref(), Some("/dev/dri/renderD128"));

        let mut bad = NodeHealthCheckConfig {
            vaapi_device: Some("/dev/dri/../etc/passwd".into()),
            ..Default::default()
        };
        assert!(bad.validate_and_normalize().is_err());
    }
}
