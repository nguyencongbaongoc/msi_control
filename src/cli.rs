use msi_contracts::FanProfile;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMode {
    Help,
    DumpSensors,
    DumpRawHwinfo(PathBuf),
    ImportConfig(PathBuf),
    UiWindow,
    HeadlessBench,
    Tray,
}

#[derive(Debug, Clone)]
pub struct CliOptions {
    pub mode: RunMode,
    pub dry_run: bool,
    pub enable_fan_write: bool,
    pub profile_override: Option<FanProfile>,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            mode: RunMode::Tray,
            dry_run: true,
            enable_fan_write: false,
            profile_override: None,
        }
    }
}

pub fn parse_args<I>(args: I) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = String>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                opts.mode = RunMode::Help;
                return Ok(opts);
            }
            "--dry-run" => {
                opts.dry_run = true;
                opts.enable_fan_write = false;
            }
            "--enable-fan-write" => {
                opts.dry_run = false;
                opts.enable_fan_write = true;
            }
            "--dump-sensors" => {
                opts.mode = RunMode::DumpSensors;
            }
            "--dump-raw-hwinfo" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "--dump-raw-hwinfo requires an output file path outside the git repo".to_string())?;
                opts.mode = RunMode::DumpRawHwinfo(PathBuf::from(path));
            }
            "--headless-bench" => {
                opts.mode = RunMode::HeadlessBench;
            }
            "--ui-window" => {
                opts.mode = RunMode::UiWindow;
            }
            "--import-config" => {
                let path = iter
                    .next()
                    .ok_or_else(|| "--import-config requires a file path".to_string())?;
                opts.mode = RunMode::ImportConfig(PathBuf::from(path));
            }
            "--profile" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--profile requires <silent|balanced|gaming|bios-auto>".to_string())?;
                let parsed = FanProfile::from_str(&val).map_err(|e| e.to_string())?;
                opts.profile_override = Some(parsed);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(opts)
}

pub fn help_text() -> &'static str {
    concat!(
        "msi_lite - Lightweight MSI B560M-A PRO telemetry & fan control\n",
        "\n",
        "SAFETY DEFAULT: Read-Only / Dry-Run is ENABLED by default (PWM writes disabled).\n",
        "\n",
        "USAGE:\n",
        "  msi_lite.exe [OPTIONS]\n",
        "\n",
        "OPTIONS:\n",
        "  --dry-run                              Force Read-Only mode (default: true)\n",
        "  --enable-fan-write                     Unlock PWM writes ONLY if verified board backend is active\n",
        "  --dump-sensors                         Read 1 live telemetry snapshot as JSON and exit\n",
        "  --dump-raw-hwinfo <path>               Dump raw HWiNFO SHM groups/elements to an outside-repo file\n",
        "  --import-config <path>                 Import legacy fan curve/config into %APPDATA%\\msi_lite\\config.toml\n",
        "  --profile <silent|balanced|gaming|bios-auto>  Apply profile on startup\n",
        "  --headless-bench                       Run Tray polling loop without UI for scripts/bench.ps1\n",
        "  --ui-window                            Internal dashboard viewport mode (launched by Tray)\n",
        "  -h, --help                             Print this help message and safety defaults\n",
    )
}
