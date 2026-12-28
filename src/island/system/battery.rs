//! Supplemental, read-only BLE Battery Service. Never pair, force a connection,
//! subscribe to unrelated services, write GATT values or issue vendor packets.
use crate::{
    island::api::{wake, Context, Page},
    wireless::{Device, Kind},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{RuntimeType, HSTRING},
    Devices::{
        Bluetooth::{
            BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
            GenericAttributeProfile::{
                GattCharacteristicProperties, GattCharacteristicUuids, GattCommunicationStatus,
                GattServiceUuids,
            },
        },
        Enumeration::{DeviceAccessInformation, DeviceAccessStatus, DeviceInformation},
    },
    Foundation::{AsyncStatus, IAsyncOperation},
    Storage::Streams::DataReader,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

const PERMISSION: &str = "system_ble_battery";

#[derive(Clone, Debug, PartialEq)]
struct Level {
    id: String,
    name: String,
    percent: u8,
}

enum Response {
    Discovered(Vec<(HSTRING, bool)>),
    Values(Vec<Level>),
    Unsupported,
}
struct Work {
    stop: Arc<AtomicBool>,
    rx: Receiver<Response>,
}
impl Drop for Work {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Probe {
    pending: Option<Work>,
    values: Vec<Level>,
    due: Option<Instant>,
    prompt: bool,
    failed: bool,
    subscribed: bool,
    refresh: bool,
}

fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>, stop: &AtomicBool, deadline: Instant) -> Option<T> {
    while op.Status().ok()? == AsyncStatus::Started {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = op.Cancel();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    op.GetResults().ok()
}

fn discover(stop: &AtomicBool) -> Option<Response> {
    let query =
        BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)
            .ok()?;
    let entries = wait(
        DeviceInformation::FindAllAsyncAqsFilter(&query).ok()?,
        stop,
        Instant::now() + Duration::from_secs(3),
    )?;
    let mut devices = Vec::new();
    for info in entries.into_iter().take(16) {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if !info.Pairing().and_then(|p| p.IsPaired()).unwrap_or(false) {
            continue;
        }
        let Ok(id) = info.Id() else { continue };
        let status = DeviceAccessInformation::CreateFromId(&id).and_then(|a| a.CurrentStatus());
        match status {
            Ok(DeviceAccessStatus::Allowed) => devices.push((id, true)),
            Ok(DeviceAccessStatus::Unspecified) => devices.push((id, false)),
            _ => {}
        }
    }
    Some(Response::Discovered(devices))
}

fn percentage(len: u32, value: u8) -> Option<u8> {
    (len == 1 && value <= 100).then_some(value)
}

fn battery(device: &BluetoothLEDevice, stop: &AtomicBool, deadline: Instant) -> Option<Level> {
    if !matches!(
        device.ConnectionStatus(),
        Ok(BluetoothConnectionStatus::Connected)
    ) || stop.load(Ordering::Acquire)
    {
        return None;
    }
    let address = device.BluetoothAddress().ok()?;
    if address == 0 {
        return None;
    }
    let service = GattServiceUuids::Battery().ok()?;
    let level = GattCharacteristicUuids::BatteryLevel().ok()?;
    let services = wait(
        device
            .GetGattServicesForUuidWithCacheModeAsync(service, BluetoothCacheMode::Cached)
            .ok()?,
        stop,
        deadline,
    )?;
    if services.Status().ok()? != GattCommunicationStatus::Success {
        return None;
    }
    for service in services.Services().ok()?.into_iter().take(4) {
        let read = || -> Option<u8> {
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return None;
            }
            let result = wait(
                service
                    .GetCharacteristicsForUuidWithCacheModeAsync(level, BluetoothCacheMode::Cached)
                    .ok()?,
                stop,
                deadline,
            )?;
            if result.Status().ok()? != GattCommunicationStatus::Success {
                return None;
            }
            for attr in result.Characteristics().ok()?.into_iter().take(4) {
                if attr.CharacteristicProperties().ok()?.0 & GattCharacteristicProperties::Read.0 == 0 {
                    continue;
                }
                if stop.load(Ordering::Acquire)
                    || Instant::now() >= deadline
                    || device.ConnectionStatus().ok()? != BluetoothConnectionStatus::Connected
                {
                    return None;
                }
                let reply = wait(
                    attr.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
                        .ok()?,
                    stop,
                    deadline,
                )?;
                if reply.Status().ok()? != GattCommunicationStatus::Success {
                    continue;
                }
                let data = DataReader::FromBuffer(&reply.Value().ok()?).ok()?;
                let size = data.UnconsumedBufferLength().ok()?;
                if size == 1 {
                    if let Some(v) = percentage(size, data.ReadByte().ok()?) {
                        return Some(v);
                    }
                }
            }
            None
        };
        let percent = read();
        let _ = service.Close();
        if let Some(percent) = percent {
            let raw = device.Name().ok()?.to_string();
            let name = raw
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(96)
                .collect::<String>();
            return Some(Level {
                id: format!("bt:{address:012x}"),
                name,
                percent,
            });
        }
    }
    None
}

fn request(devices: Vec<IAsyncOperation<BluetoothLEDevice>>, stop: &AtomicBool) -> Option<Response> {
    let end = Instant::now() + Duration::from_secs(8);
    let mut results = Vec::new();
    for pending in devices {
        if stop.load(Ordering::Acquire) || Instant::now() >= end {
            let _ = pending.Cancel();
            continue;
        }
        let limit = end.min(Instant::now() + Duration::from_millis(1500));
        let Some(device) = wait(pending, stop, limit) else {
            continue;
        };
        let expires = end.min(Instant::now() + Duration::from_millis(2300));
        if let Some(value) = battery(&device, stop, expires) {
            results.push(value);
        }
        let _ = device.Close();
    }
    Some(Response::Values(results))
}

fn work(host: isize, action: impl FnOnce(&AtomicBool) -> Option<Response> + Send + 'static) -> Option<Work> {
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    std::thread::Builder::new()
        .name("island-ble-battery".into())
        .spawn(move || {
            let ready = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
            let result = if ready && !cancel.load(Ordering::Acquire) {
                action(&cancel)
            } else {
                None
            };
            if !cancel.load(Ordering::Acquire) && tx.send(result.unwrap_or(Response::Unsupported)).is_ok() {
                wake(host);
            }
            if ready {
                unsafe {
                    RoUninitialize();
                }
            }
        })
        .ok()?;
    Some(Work { rx, stop })
}

impl Probe {
    pub fn manual(&mut self) {
        self.prompt = true;
        self.refresh = true;
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn poll(&mut self, ctx: &Context, hotplug: bool) -> bool {
        let visible = ctx.page == Some(Page::Devices);
        let wanted = ctx.on("devices") && ctx.on(PERMISSION) && (visible || ctx.on("system_battery_alerts"));
        if !wanted {
            let changed = self.subscribed || !self.values.is_empty();
            *self = Self::default();
            return changed;
        }
        let mut changed = false;
        self.subscribed = true;
        if hotplug {
            // A value from the old connection must never be published after
            // unplugging. Coalesce bursts before asking Windows again.
            self.pending = None;
            self.values.clear();
            self.due = Some(Instant::now() + Duration::from_secs(2));
            changed = true;
        }
        if let Some(job) = &self.pending {
            let result = match job.rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => Response::Unsupported,
            };
            self.pending = None;
            changed = true;
            match result {
                Response::Discovered(ids) => {
                    // FromIdAsync has a UI-thread requirement. Only initiate
                    // access from this callback; all waits happen on the worker.
                    let mut requests = Vec::new();
                    let mut can_prompt = std::mem::take(&mut self.prompt) && visible && !ctx.quiet;
                    for (id, allowed) in ids {
                        if !allowed && !can_prompt {
                            continue;
                        }
                        if !allowed {
                            can_prompt = false;
                        }
                        if let Ok(op) = BluetoothLEDevice::FromIdAsync(&id) {
                            requests.push(op);
                        }
                    }
                    if requests.is_empty() {
                        self.values.clear();
                        self.failed = true;
                    } else {
                        self.pending = work(ctx.host, move |stop| request(requests, stop));
                        self.failed = self.pending.is_none();
                    }
                }
                Response::Values(results) => {
                    self.failed = results.is_empty();
                    self.values = results;
                }
                Response::Unsupported => {
                    self.values.clear();
                    self.failed = true;
                }
            }
        }
        if self.pending.is_none() && (self.refresh || self.due.is_none_or(|when| Instant::now() >= when)) {
            self.refresh = false;
            self.due = Some(Instant::now() + Duration::from_secs(120));
            self.pending = work(ctx.host, discover);
            self.failed = self.pending.is_none();
            changed = true;
        }
        changed
    }

    pub fn merge(&self, items: &mut Vec<Device>) {
        for result in &self.values {
            if let Some(existing) = items.iter_mut().find(|item| item.id == result.id) {
                existing.level = result.percent;
                existing.asleep = false;
                existing.known = true;
            } else {
                items.push(Device {
                    id: result.id.clone(),
                    kind: Kind::Other,
                    name: if result.name.is_empty() {
                        crate::i18n::t("Bluetooth device").into()
                    } else {
                        result.name.clone()
                    },
                    level: result.percent,
                    charging: false,
                    asleep: false,
                    known: true,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn battery_level_accepts_only_a_single_percentage_octet() {
        assert_eq!(percentage(0, 0), None);
        assert_eq!(percentage(1, 0), Some(0));
        assert_eq!(percentage(1, 100), Some(100));
        assert_eq!(percentage(1, 101), None);
        assert_eq!(percentage(1, 255), None);
        assert_eq!(percentage(2, 73), None);
    }
    #[test]
    fn gatt_and_windows_metadata_share_one_device_without_losing_name() {
        let mut items = vec![Device {
            id: "bt:000000000001".into(),
            name: "Original".into(),
            kind: Kind::Other,
            level: 0,
            known: false,
            asleep: true,
            charging: false,
        }];
        let probe = Probe {
            values: vec![Level {
                id: "bt:000000000001".into(),
                name: "BLE".into(),
                percent: 75,
            }],
            ..Probe::default()
        };
        probe.merge(&mut items);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].level, 75);
        assert!(items[0].known && !items[0].asleep);
        assert_eq!(items[0].name, "Original");
    }
}
