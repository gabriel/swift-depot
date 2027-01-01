//! The cache models standard arm64 Swift Build invocations. Keep unfamiliar
//! flags in the key, except where their contents or outputs are opaque.
use super::super::{Build, option};
use crate::{
    store::key,
    swiftpm::{Graph, Input},
    toolchain,
};
use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Platform {
    Mac,
    Simulator,
    Device,
}

impl Platform {
    pub fn sdk(self) -> &'static str {
        match self {
            Self::Mac => "macos",
            Self::Simulator | Self::Device => "ios",
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Self::Mac => "",
            Self::Simulator => "-iphonesimulator",
            Self::Device => "-iphoneos",
        }
    }

    pub fn triple(self) -> &'static str {
        match self {
            Self::Mac => "arm64-apple-macos",
            Self::Simulator => "arm64-apple-ios-simulator",
            Self::Device => "arm64-apple-ios",
        }
    }

    pub fn generic_destination(self) -> &'static str {
        match self {
            Self::Mac => "platform=macOS,arch=arm64",
            Self::Simulator => "generic/platform=iOS Simulator",
            Self::Device => "generic/platform=iOS",
        }
    }

    fn from_sdk(sdk: &str) -> Result<Self> {
        if sdk.starts_with("iphonesimulator") {
            Ok(Self::Simulator)
        } else if sdk.starts_with("iphoneos") {
            Ok(Self::Device)
        } else if sdk.starts_with("macosx") {
            Ok(Self::Mac)
        } else {
            bail!("unsupported SDK")
        }
    }

    fn destination(dest: &str) -> Result<Self> {
        let mut choice = None;
        for value in dest.trim_start_matches("generic/").split(',') {
            match value.trim() {
                "platform=macOS" => choice = Some(Self::Mac),
                "platform=iOS Simulator" => choice = Some(Self::Simulator),
                "platform=iOS" => choice = Some(Self::Device),
                arg if arg.starts_with("arch=") => ensure!(arg == "arch=arm64", "expected arm64"),
                arg if arg.starts_with("variant=") => bail!("unsupported destination variant"),
                _ => (),
            }
        }
        choice.context("expected a macOS or iOS destination")
    }
}

pub(super) struct Settings {
    pub id: String,
    pub platform: Platform,
    pub configuration: String,
    xcode: bool,
    derived: Option<PathBuf>,
}

fn configuration(value: &str) -> Result<&'static str> {
    match value {
        "debug" | "Debug" => Ok("Debug"),
        "release" | "Release" => Ok("Release"),
        _ => bail!("unsupported configuration"),
    }
}

// A scheme can default to an iPhone or to a custom configuration. Only
// query Xcode when the caller hasn't already specified both settings.
fn defaults(input: &Input, packages: &Path) -> Result<(Platform, &'static str)> {
    let mut cmd = input.xcode_command(packages)?.context("missing scheme")?;
    let temp = tempfile::tempdir_in(packages.parent().unwrap())?;
    cmd.arg("-derivedDataPath")
        .arg(temp.path().join("Index"))
        .arg("-disableAutomaticPackageResolution")
        .args(super::stage::arguments(input)?)
        .args(["-showBuildSettings", "-json"]);
    let rows: Vec<serde_json::Value> = super::products::capture(cmd)?;
    let mut defaults = None;
    for row in rows {
        let settings = &row["buildSettings"];
        let platform = Platform::from_sdk(
            settings["PLATFORM_NAME"]
                .as_str()
                .context("missing platform")?,
        )?;
        let config = configuration(
            settings["CONFIGURATION"]
                .as_str()
                .context("missing configuration")?,
        )?;
        ensure!(
            defaults.is_none_or(|d| d == (platform, config)),
            "multiple scheme platforms or configurations"
        );
        defaults = Some((platform, config));
    }
    defaults.context("no available build settings")
}

impl Settings {
    pub fn new(build: &Build, graph: &Graph, packages: &Path, cache: &Path) -> Result<Self> {
        let xcode = build.input.is_xcode();
        let mut args = vec![OsString::from(if xcode { "xcode" } else { "swiftpm" })];
        ensure!(env::consts::ARCH == "aarch64", "expected Apple Silicon");
        let mut derived = None;
        let mut config = None;
        let mut platform = None;
        let mut select = |sdk| -> Result<()> {
            ensure!(platform.is_none_or(|p| p == sdk), "conflicting platforms");
            platform = Some(sdk);
            Ok(())
        };
        let mut extra = build.input.extra().iter();
        while let Some(arg) = extra.next() {
            let flag = option(arg);
            let value = arg.to_str().context("expected UTF-8 build settings")?;
            let mut take = || {
                extra
                    .next()
                    .and_then(|s| s.to_str())
                    .context("missing option value")
            };
            match (xcode, flag) {
                (true, b"-derivedDataPath") => {
                    let path = take()?;
                    derived = Some(match &build.input {
                        Input::Package { directory, .. } => {
                            std::path::absolute(directory.join(path))?
                        }
                        Input::Xcode { .. } => std::path::absolute(path)?,
                    });
                    continue;
                }
                // Native job limits affect scheduling, not the library inputs.
                // Keep them on the actual commands while sharing the same key.
                (true, b"-packageCachePath" | b"-resultBundlePath" | b"-jobs")
                | (false, b"--product" | b"--target" | b"--cache-path" | b"--jobs" | b"-j") => {
                    if !value.contains('=') {
                        take()?;
                    }
                    continue;
                }
                (true, b"-quiet") | (false, b"-q" | b"--quiet" | b"--verbose") => continue,
                (true, b"-configuration") | (false, b"-c" | b"--configuration") => {
                    config = Some(configuration(
                        value
                            .split_once('=')
                            .map(|(_, v)| v)
                            .map_or_else(&mut take, Ok)?,
                    )?);
                    continue;
                }
                (true, b"-destination") => {
                    let dest = take()?;
                    select(Platform::destination(dest)?)?;
                    args.extend([arg.clone(), dest.into()]);
                    continue;
                }
                (true, b"-sdk") => {
                    let sdk = take()?;
                    select(Platform::from_sdk(sdk)?)?;
                    args.extend([arg.clone(), sdk.into()]);
                    continue;
                }
                (true, b"SDKROOT") => {
                    select(Platform::from_sdk(value.trim_start_matches("SDKROOT="))?)?
                }
                // Both precompiled commands request the same architecture
                // by default. The target triple already identifies this slice.
                (true, b"ARCHS") => {
                    ensure!(value == "ARCHS=arm64", "expected arm64");
                    continue;
                }
                (false, b"--arch") => {
                    let arch = value
                        .split_once('=')
                        .map_or_else(&mut take, |(_, v)| Ok(v))?;
                    ensure!(arch == "arm64", "expected arm64");
                    continue;
                }
                (
                    true,
                    b"-xcconfig"
                    | b"-arch"
                    | b"SWIFT_EXEC"
                    | b"SWIFT_INCLUDE_PATHS"
                    | b"CONFIGURATION"
                    | b"BUILD_DIR"
                    | b"CONFIGURATION_BUILD_DIR"
                    | b"SYMROOT"
                    | b"OBJROOT",
                )
                | (
                    false,
                    b"--build-system"
                    | b"--build-tests"
                    | b"--triple"
                    | b"--swift-sdk"
                    | b"--sdk"
                    | b"--traits"
                    | b"--enable-all-traits"
                    | b"--disable-default-traits",
                ) => bail!("unsupported build override"),
                _ => (),
            }
            ensure!(!value.starts_with('@'), "response file");
            args.push(arg.clone());
        }
        ensure!(
            env::var_os("XCODE_XCCONFIG_FILE").is_none(),
            "external xcconfig"
        );
        if matches!(build.input, Input::Xcode { .. }) && (config.is_none() || platform.is_none()) {
            let (sdk, name) = defaults(&build.input, packages)?;
            ensure!(
                platform.replace(sdk).is_none_or(|p| p == sdk),
                "conflicting platforms"
            );
            ensure!(
                config.is_none_or(|c| c == name),
                "conflicting configuration"
            );
            config = Some(name);
        }
        let platform = platform.unwrap_or(Platform::Mac);
        let config = config.unwrap_or("Debug");
        let configuration = format!("{config}{}", platform.suffix());
        let other_version = if xcode {
            toolchain::swift(cache)?
        } else {
            toolchain::xcode()?
        };
        let sdk = match platform {
            Platform::Mac => "macosx",
            Platform::Simulator => "iphonesimulator",
            Platform::Device => "iphoneos",
        };
        let sdk_build = std::process::Command::new("xcrun")
            .args(["--sdk", sdk, "--show-sdk-build-version"])
            .output()?;
        ensure!(
            sdk_build.status.success() && !sdk_build.stdout.is_empty(),
            "SDK build unavailable"
        );
        let mut fields: Vec<&[u8]> = vec![
            b"swiftdepot-dependency-build-v3",
            &graph.toolchain,
            &other_version,
            &sdk_build.stdout,
            env::consts::ARCH.as_bytes(),
            platform.triple().as_bytes(),
            configuration.as_bytes(),
            if build.no_compiler_cache {
                b"uncached"
            } else {
                b"default"
            },
        ];
        let developer = toolchain::developer_directory()
            .map(|d| d.as_os_str().to_owned())
            .or_else(|| env::var_os("DEVELOPER_DIR"))
            .unwrap_or_default();
        fields.push(developer.as_encoded_bytes());
        let vars = [
            "TOOLCHAINS",
            "SDKROOT",
            "MACOSX_DEPLOYMENT_TARGET",
            "IPHONEOS_DEPLOYMENT_TARGET",
            "SWIFT_EXEC",
            "SWIFTFLAGS",
            "OTHER_SWIFT_FLAGS",
            "SWIFT_ACTIVE_COMPILATION_CONDITIONS",
            "SWIFTDEPOT_BUILD_ENV",
        ]
        .map(|var| env::var_os(var).unwrap_or_default());
        fields.extend(vars.iter().chain(&args).map(|a| a.as_encoded_bytes()));
        Ok(Self {
            id: key(&fields),
            xcode,
            derived,
            platform,
            configuration,
        })
    }

    pub fn output(&self, packages: &Path) -> PathBuf {
        if self.xcode {
            self.derived
                .clone()
                .unwrap_or_else(|| packages.with_added_extension("DerivedData"))
                .join("Build")
        } else {
            packages.join("out")
        }
    }

    pub fn products(&self, packages: &Path) -> PathBuf {
        self.output(packages)
            .join("Products")
            .join(&self.configuration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_distinguish_device_simulator_and_host() -> Result<()> {
        for (dest, sdk, expected, suffix) in [
            ("platform=macOS,arch=arm64", "macosx27.3", Platform::Mac, ""),
            (
                "generic/platform=iOS Simulator",
                "iphonesimulator27.3",
                Platform::Simulator,
                "-iphonesimulator",
            ),
            (
                "generic/platform=iOS",
                "iphoneos27.3",
                Platform::Device,
                "-iphoneos",
            ),
        ] {
            assert_eq!(Platform::from_sdk(sdk)?, expected);
            assert_eq!(Platform::destination(dest)?, expected);
            assert_eq!(expected.suffix(), suffix);
            assert_eq!(
                Platform::destination(expected.generic_destination())?,
                expected
            );
        }
        assert_ne!(Platform::Simulator.triple(), Platform::Device.triple());
        for dest in [
            "platform=macOS,arch=x86_64",
            "platform=macOS,variant=Mac Catalyst",
            "platform=visionOS",
            "id=123",
        ] {
            assert!(Platform::destination(dest).is_err());
        }
        assert!(Platform::from_sdk("appletvos").is_err());
        Ok(())
    }
}
