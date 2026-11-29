//! Device snapshots and pure diffing used by [`crate::UsbBridge::spawn_watcher`].

use std::collections::BTreeMap;

use winios_core::{
    AppEvent, DeviceConnectionState, DeviceInfo, DeviceStatus, UsbLinkState, UsbLinkStatus,
};

use crate::UsbipdDevice;

/// State of one iOS device as seen by libimobiledevice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IosDeviceState {
    /// Paired and fully readable.
    Ready(DeviceInfo),
    /// Visible but not trusted / paired (info may be partial).
    Unpaired(DeviceInfo),
    /// Visible but querying it failed.
    Error(String),
}

impl IosDeviceState {
    /// The connection state reported to the UI.
    pub fn connection_state(&self) -> DeviceConnectionState {
        match self {
            Self::Ready(_) => DeviceConnectionState::Ready,
            Self::Unpaired(_) => DeviceConnectionState::Unpaired,
            Self::Error(_) => DeviceConnectionState::Error,
        }
    }

    /// Device info, if any.
    pub fn info(&self) -> Option<&DeviceInfo> {
        match self {
            Self::Ready(i) | Self::Unpaired(i) => Some(i),
            Self::Error(_) => None,
        }
    }
}

/// Point-in-time view of USB (usbipd) and iOS (libimobiledevice) devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSnapshot {
    /// usbipd devices keyed by bus id.
    pub usb: BTreeMap<String, UsbipdDevice>,
    /// iOS devices keyed by UDID.
    pub ios: BTreeMap<String, IosDeviceState>,
}

impl DeviceSnapshot {
    /// Snapshot from lists.
    pub fn from_parts(
        usb: impl IntoIterator<Item = UsbipdDevice>,
        ios: impl IntoIterator<Item = (String, IosDeviceState)>,
    ) -> Self {
        Self {
            usb: usb.into_iter().map(|d| (d.busid.clone(), d)).collect(),
            ios: ios.into_iter().collect(),
        }
    }
}

/// Whether `dev` matches the configured Apple vendor id.
pub fn is_vendor(dev: &UsbipdDevice, vendor_id: &str) -> bool {
    dev.vid.eq_ignore_ascii_case(vendor_id.trim())
}

/// `UsbLinkStatus` payload for a device.
pub fn link_status(dev: &UsbipdDevice, state: UsbLinkState) -> UsbLinkStatus {
    UsbLinkStatus {
        busid: dev.busid.clone(),
        vid_pid: format!("{}:{}", dev.vid, dev.pid),
        description: dev.description.clone(),
        state,
    }
}

fn usb_connection_state(dev: &UsbipdDevice) -> DeviceConnectionState {
    if dev.state == UsbLinkState::Attached {
        DeviceConnectionState::AttachedToWsl
    } else {
        DeviceConnectionState::UsbDetected
    }
}

/// `DeviceStatus` for an Apple USB device (no UDID is known at the USB layer).
pub fn usb_device_status(dev: &UsbipdDevice, state: DeviceConnectionState) -> DeviceStatus {
    let message = match state {
        DeviceConnectionState::AttachedToWsl => {
            format!("{} (bus {}) attached to WSL2", dev.description, dev.busid)
        }
        DeviceConnectionState::Disconnected => {
            format!("{} (bus {}) unplugged", dev.description, dev.busid)
        }
        _ => format!("{} detected on USB bus {}", dev.description, dev.busid),
    };
    DeviceStatus {
        udid: None,
        state,
        info: None,
        message: Some(message),
    }
}

fn ios_status(udid: &str, state: &IosDeviceState) -> DeviceStatus {
    let message = match state {
        IosDeviceState::Ready(_) => None,
        IosDeviceState::Unpaired(_) => {
            Some("unlock the device and tap \"Trust This Computer\"".to_string())
        }
        IosDeviceState::Error(e) => Some(e.clone()),
    };
    DeviceStatus {
        udid: Some(udid.to_string()),
        state: state.connection_state(),
        info: state.info().cloned(),
        message,
    }
}

/// Events describing the transition `prev → cur`. Nothing is emitted for
/// unchanged devices, so polling an unchanged system is silent.
///
/// * every usbipd device: `UsbLink` when it appears or its state changes,
///   `UsbLink(Detached)` when it disappears;
/// * Apple USB devices additionally: `DeviceStatus` (`UsbDetected` /
///   `AttachedToWsl` / `Disconnected`, `udid = None`);
/// * iOS devices: `DeviceStatus` (`Ready` / `Unpaired` / `Error`) when the state or
///   info changes, `Disconnected` when they vanish.
pub fn diff_snapshots(
    prev: &DeviceSnapshot,
    cur: &DeviceSnapshot,
    vendor_id: &str,
) -> Vec<AppEvent> {
    let mut events = Vec::new();

    for (busid, dev) in &cur.usb {
        let old = prev.usb.get(busid);
        if old.map(|o| o.state) != Some(dev.state) || old.map(|o| &o.vid) != Some(&dev.vid) {
            events.push(AppEvent::UsbLink(link_status(dev, dev.state)));
        }
        if is_vendor(dev, vendor_id) {
            let new_state = usb_connection_state(dev);
            let old_state = old
                .filter(|o| is_vendor(o, vendor_id))
                .map(usb_connection_state);
            if old_state != Some(new_state) {
                events.push(AppEvent::DeviceStatus(usb_device_status(dev, new_state)));
            }
        }
    }
    for (busid, dev) in &prev.usb {
        if !cur.usb.contains_key(busid) {
            events.push(AppEvent::UsbLink(link_status(dev, UsbLinkState::Detached)));
            if is_vendor(dev, vendor_id) {
                events.push(AppEvent::DeviceStatus(usb_device_status(
                    dev,
                    DeviceConnectionState::Disconnected,
                )));
            }
        }
    }

    for (udid, state) in &cur.ios {
        if prev.ios.get(udid) != Some(state) {
            events.push(AppEvent::DeviceStatus(ios_status(udid, state)));
        }
    }
    for (udid, state) in &prev.ios {
        if !cur.ios.contains_key(udid) {
            events.push(AppEvent::DeviceStatus(DeviceStatus {
                udid: Some(udid.clone()),
                state: DeviceConnectionState::Disconnected,
                info: state.info().cloned(),
                message: None,
            }));
        }
    }
    events
}

/// Bus ids of Apple devices that should be auto-attached: present in `cur`, not
/// attached, and new or changed since `prev` (so a failing attach is not retried
/// on every poll).
pub fn attach_candidates(
    prev: &DeviceSnapshot,
    cur: &DeviceSnapshot,
    vendor_id: &str,
) -> Vec<String> {
    cur.usb
        .values()
        .filter(|d| is_vendor(d, vendor_id) && d.state != UsbLinkState::Attached)
        .filter(|d| prev.usb.get(&d.busid).map(|o| o.state) != Some(d.state))
        .map(|d| d.busid.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(busid: &str, vid: &str, state: UsbLinkState) -> UsbipdDevice {
        UsbipdDevice {
            busid: busid.into(),
            vid: vid.into(),
            pid: "12a8".into(),
            description: "Apple Mobile Device USB Composite Device".into(),
            state,
        }
    }

    fn info(udid: &str) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: "iPhone".into(),
            ..DeviceInfo::default()
        }
    }

    #[test]
    fn unchanged_is_silent() {
        let s = DeviceSnapshot::from_parts(
            [dev("2-4", "05ac", UsbLinkState::Attached)],
            [("u1".to_string(), IosDeviceState::Ready(info("u1")))],
        );
        assert!(diff_snapshots(&s, &s, "05ac").is_empty());
        assert!(attach_candidates(&s, &s, "05ac").is_empty());
    }

    #[test]
    fn new_devices_emit_link_and_status() {
        let prev = DeviceSnapshot::default();
        let cur = DeviceSnapshot::from_parts(
            [
                dev("2-4", "05ac", UsbLinkState::NotShared),
                dev("1-3", "046d", UsbLinkState::Shared),
            ],
            [],
        );
        let ev = diff_snapshots(&prev, &cur, "05AC");
        assert_eq!(ev.len(), 3, "{ev:#?}");
        assert!(ev.iter().any(|e| matches!(e, AppEvent::UsbLink(l) if l.busid == "1-3" && l.state == UsbLinkState::Shared)));
        assert!(ev.iter().any(
            |e| matches!(e, AppEvent::UsbLink(l) if l.busid == "2-4" && l.vid_pid == "05ac:12a8")
        ));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::UsbDetected && s.udid.is_none())));
        assert_eq!(
            attach_candidates(&prev, &cur, "05ac"),
            vec!["2-4".to_string()]
        );
    }

    #[test]
    fn state_change_and_removal() {
        let prev = DeviceSnapshot::from_parts(
            [
                dev("2-4", "05ac", UsbLinkState::Shared),
                dev("1-3", "046d", UsbLinkState::Shared),
            ],
            [("u1".to_string(), IosDeviceState::Unpaired(info("u1")))],
        );
        let cur = DeviceSnapshot::from_parts(
            [dev("2-4", "05ac", UsbLinkState::Attached)],
            [("u1".to_string(), IosDeviceState::Ready(info("u1")))],
        );
        let ev = diff_snapshots(&prev, &cur, "05ac");
        assert!(ev.contains(&AppEvent::UsbLink(link_status(
            &cur.usb["2-4"],
            UsbLinkState::Attached
        ))));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::AttachedToWsl)));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::UsbLink(l) if l.busid == "1-3" && l.state == UsbLinkState::Detached)));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.udid.as_deref() == Some("u1") && s.state == DeviceConnectionState::Ready && s.info.is_some())));
        assert_eq!(ev.len(), 4, "{ev:#?}");
        // Attached devices are never candidates.
        assert!(attach_candidates(&prev, &cur, "05ac").is_empty());

        let gone = DeviceSnapshot::default();
        let ev = diff_snapshots(&cur, &gone, "05ac");
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.udid.as_deref() == Some("u1") && s.state == DeviceConnectionState::Disconnected)));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.udid.is_none() && s.state == DeviceConnectionState::Disconnected)));
        assert!(ev
            .iter()
            .any(|e| matches!(e, AppEvent::UsbLink(l) if l.state == UsbLinkState::Detached)));
    }

    #[test]
    fn failed_attach_not_retried_until_change() {
        let a = DeviceSnapshot::from_parts([dev("2-4", "05ac", UsbLinkState::NotShared)], []);
        assert!(attach_candidates(&a, &a, "05ac").is_empty());
        let b = DeviceSnapshot::from_parts([dev("2-4", "05ac", UsbLinkState::Shared)], []);
        assert_eq!(attach_candidates(&a, &b, "05ac"), vec!["2-4".to_string()]);
    }

    #[test]
    fn unpaired_and_error_messages() {
        let cur = DeviceSnapshot::from_parts(
            [],
            [
                ("u1".to_string(), IosDeviceState::Unpaired(info("u1"))),
                ("u2".to_string(), IosDeviceState::Error("boom".into())),
            ],
        );
        let ev = diff_snapshots(&DeviceSnapshot::default(), &cur, "05ac");
        assert_eq!(ev.len(), 2);
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::Unpaired && s.message.as_deref().is_some_and(|m| m.contains("Trust")))));
        assert!(ev.iter().any(|e| matches!(e, AppEvent::DeviceStatus(s) if s.state == DeviceConnectionState::Error && s.info.is_none())));
    }
}
