//! User-facing error rendering and actionable hints.

use winios_bootstrap::BootstrapError;
use winios_build_pipeline::BuildError;
use winios_core::CoreError;
use winios_mirror_engine::MirrorError;
use winios_signer::SignError;
use winios_telemetry::TelemetryError;
use winios_usb_bridge::UsbError;
use winios_vm_engine::VmError;

/// Find the [`CoreError`] wrapped somewhere in `err` (library errors wrap it
/// transparently, so it does not appear in the `source()` chain).
pub fn core_error(err: &anyhow::Error) -> Option<&CoreError> {
    for cause in err.chain() {
        if let Some(c) = cause.downcast_ref::<CoreError>() {
            return Some(c);
        }
        let inner = if let Some(BootstrapError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(VmError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(BuildError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(SignError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(UsbError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(TelemetryError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else if let Some(MirrorError::Core(c)) = cause.downcast_ref() {
            Some(c)
        } else {
            None
        };
        if inner.is_some() {
            return inner;
        }
    }
    None
}

/// Whether the error means the operation was cancelled.
pub fn is_cancelled(err: &anyhow::Error) -> bool {
    if matches!(core_error(err), Some(CoreError::Cancelled)) {
        return true;
    }
    err.chain()
        .any(|c| matches!(c.downcast_ref::<BuildError>(), Some(BuildError::Cancelled)))
}

/// A short "what to do next" hint for well-known failures.
pub fn hint_for(err: &anyhow::Error) -> Option<String> {
    if let Some(core) = core_error(err) {
        return match core {
            CoreError::BinaryNotFound(bin) => Some(format!(
                "`{bin}` is missing — run `winios doctor` to see what is installed, then `winios setup`"
            )),
            CoreError::NotImplemented(what) => Some(format!(
                "`{what}` is not available in this build of WinIOS Studio yet"
            )),
            CoreError::Timeout { .. } => {
                Some("the tool did not respond in time — check `winios status` and retry".into())
            }
            CoreError::Config { .. } => {
                Some("fix the file by hand, or run `winios config reset` to restore defaults".into())
            }
            _ => None,
        };
    }
    for cause in err.chain() {
        if let Some(e) = cause.downcast_ref::<VmError>() {
            return match e {
                VmError::NotRunning => Some("start the build VM with `winios up`".into()),
                VmError::DockerUnavailable(_) => {
                    Some("start Docker Desktop (or the Docker service in WSL2) and retry".into())
                }
                VmError::KvmUnavailable(_) => Some(
                    "enable nested virtualization for WSL2 (`nestedVirtualization=true` in .wslconfig) and run `wsl --shutdown`".into(),
                ),
                _ => None,
            };
        }
        if let Some(e) = cause.downcast_ref::<UsbError>() {
            return match e {
                UsbError::NoDevice => Some(
                    "connect the iPhone with a USB cable, unlock it, then check `winios devices`"
                        .into(),
                ),
                UsbError::NotPaired(_) => {
                    Some("unlock the iPhone and tap \"Trust This Computer\"".into())
                }
                _ => None,
            };
        }
        if let Some(e) = cause.downcast_ref::<BuildError>() {
            return match e {
                BuildError::NoProject => Some(
                    "pass `--project <dir>` or run `winios config set build.projectDir <dir>`"
                        .into(),
                ),
                _ => None,
            };
        }
        if let Some(e) = cause.downcast_ref::<SignError>() {
            return match e {
                SignError::NotConfigured(_) => Some(
                    "configure signing, e.g. `winios config set signing.certificatePath <p12>` and `signing.provisioningProfile <file>`".into(),
                ),
                SignError::MissingPassword(var) => {
                    Some(format!("set the `{var}` environment variable to the .p12 password"))
                }
                SignError::ProfileExpired(_) => {
                    Some("download a fresh provisioning profile from the Apple Developer portal".into())
                }
                _ => None,
            };
        }
        if let Some(BootstrapError::RequiresElevation(_)) = cause.downcast_ref::<BootstrapError>() {
            return Some("re-run this command from an elevated (Administrator) terminal".into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_core_error_through_library_wrappers() {
        let err: anyhow::Error = VmError::from(CoreError::BinaryNotFound("docker".into())).into();
        assert!(matches!(core_error(&err), Some(CoreError::BinaryNotFound(b)) if b == "docker"));
        let hint = hint_for(&err).unwrap();
        assert!(hint.contains("winios setup"));

        let err: anyhow::Error = anyhow::Error::new(UsbError::from(CoreError::NotImplemented(
            "UsbBridge::detach",
        )))
        .context("detaching");
        assert!(hint_for(&err).unwrap().contains("UsbBridge::detach"));
    }

    #[test]
    fn hints_for_domain_errors() {
        let err: anyhow::Error = VmError::NotRunning.into();
        assert!(hint_for(&err).unwrap().contains("winios up"));
        let err: anyhow::Error = BuildError::NoProject.into();
        assert!(hint_for(&err).unwrap().contains("--project"));
        let err: anyhow::Error = SignError::MissingPassword("P12_PW".into()).into();
        assert!(hint_for(&err).unwrap().contains("P12_PW"));
        let err = anyhow::anyhow!("plain");
        assert!(hint_for(&err).is_none());
    }

    #[test]
    fn detects_cancellation() {
        let err: anyhow::Error = BuildError::Cancelled.into();
        assert!(is_cancelled(&err));
        let err: anyhow::Error = MirrorError::from(CoreError::Cancelled).into();
        assert!(is_cancelled(&err));
        assert!(!is_cancelled(&anyhow::anyhow!("x")));
    }
}
