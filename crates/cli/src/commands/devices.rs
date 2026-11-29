//! `winios devices` — usbipd + iOS devices.

use serde::Serialize;
use winios_core::{DeviceInfo, UsbLinkState};
use winios_usb_bridge::{UsbBridge, UsbipdDevice};

use super::print_json;
use crate::app::AppContext;
use crate::cli::DevicesArgs;
use crate::ui::{self, Palette, Tone};
use crate::{EXIT_FAILURE, EXIT_OK};

/// JSON shape of `winios devices --json`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesReport {
    /// usbipd devices (None if listing failed).
    pub usb: Option<Vec<UsbipdDevice>>,
    /// Error from `usbipd list`.
    pub usb_error: Option<String>,
    /// iOS devices (None if listing failed).
    pub ios: Option<Vec<DeviceInfo>>,
    /// Error from libimobiledevice.
    pub ios_error: Option<String>,
}

/// Display label for a usbipd link state.
pub fn link_label(state: UsbLinkState) -> (&'static str, Tone) {
    match state {
        UsbLinkState::NotShared => ("Not shared", Tone::Dim),
        UsbLinkState::Shared => ("Shared", Tone::Warning),
        UsbLinkState::Attached => ("Attached", Tone::Success),
        UsbLinkState::Detached => ("Detached", Tone::Dim),
    }
}

/// One row for a usbipd device.
pub fn format_usb_row(d: &UsbipdDevice, p: Palette) -> String {
    let (label, tone) = link_label(d.state);
    let marker = if d.is_apple() {
        p.paint(Tone::Accent, "")
    } else {
        String::new()
    };
    format!(
        "  {}  {}:{}  {}  {}{marker}",
        ui::pad(&d.busid, 6),
        d.vid,
        d.pid,
        p.paint(tone, ui::pad(label, 10)),
        d.description
    )
}

/// One row for an iOS device.
pub fn format_ios_row(d: &DeviceInfo, p: Palette) -> String {
    format!(
        "  {}  {}  iOS {} ({})  {}",
        p.bold(&d.name),
        d.product_type,
        d.product_version,
        d.build_version,
        p.paint(Tone::Dim, &d.udid)
    )
}

/// `winios devices`.
pub async fn run(ctx: &AppContext, args: &DevicesArgs) -> anyhow::Result<u8> {
    let cfg = ctx.config.get();
    let bridge = UsbBridge::new(ctx.runner.clone(), cfg.usb, cfg.general, ctx.bus.clone());
    let spinner = ctx.ui.spinner("Scanning devices…");
    let (usb, ios) = tokio::join!(bridge.list_usb_devices(), bridge.list_ios_devices());
    spinner.finish_and_clear();
    let report = DevicesReport {
        usb_error: usb.as_ref().err().map(|e| e.to_string()),
        usb: usb.ok(),
        ios_error: ios.as_ref().err().map(|e| e.to_string()),
        ios: ios.ok(),
    };
    let code = if report.usb.is_none() && report.ios.is_none() {
        EXIT_FAILURE
    } else {
        EXIT_OK
    };
    if args.json {
        print_json(ctx, &report)?;
        return Ok(code);
    }
    let p = ctx.ui.palette();
    ctx.ui.println(p.bold("USB devices (usbipd-win)"));
    match (&report.usb, &report.usb_error) {
        (Some(list), _) if list.is_empty() => ctx.ui.println(p.paint(Tone::Dim, "  none")),
        (Some(list), _) => {
            for d in list {
                ctx.ui.println(format_usb_row(d, p));
            }
        }
        (None, err) => ctx.ui.println(p.paint(
            Tone::Error,
            format!("  ✖ {}", err.as_deref().unwrap_or("unavailable")),
        )),
    }
    ctx.ui.println("");
    ctx.ui.println(p.bold("iOS devices (libimobiledevice)"));
    match (&report.ios, &report.ios_error) {
        (Some(list), _) if list.is_empty() => ctx.ui.println(p.paint(
            Tone::Dim,
            "  none — connect and unlock the iPhone, then tap \"Trust\"",
        )),
        (Some(list), _) => {
            for d in list {
                ctx.ui.println(format_ios_row(d, p));
            }
        }
        (None, err) => ctx.ui.println(p.paint(
            Tone::Error,
            format!("  ✖ {}", err.as_deref().unwrap_or("unavailable")),
        )),
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_format() {
        let d = UsbipdDevice {
            busid: "2-4".into(),
            vid: "05ac".into(),
            pid: "12a8".into(),
            description: "Apple Mobile Device USB Composite Device".into(),
            state: UsbLinkState::Attached,
        };
        assert_eq!(
            format_usb_row(&d, Palette::plain()),
            "  2-4     05ac:12a8  Attached    Apple Mobile Device USB Composite Device"
        );
        let i = DeviceInfo {
            udid: "u1".into(),
            name: "iPhone".into(),
            product_type: "iPhone15,2".into(),
            product_version: "17.5.1".into(),
            build_version: "21F90".into(),
            device_class: "iPhone".into(),
            serial_number: None,
        };
        assert_eq!(
            format_ios_row(&i, Palette::plain()),
            "  iPhone  iPhone15,2  iOS 17.5.1 (21F90)  u1"
        );
    }
}
