use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{Result, GUID},
    Win32::{
        Devices::FunctionDiscovery::{
            PKEY_Device_ContainerId, PKEY_Device_FriendlyName, PKEY_Device_InstanceId,
        },
        Foundation::ERROR_NOT_FOUND,
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        Storage::EnhancedStorage::PKEY_Devices_BatteryLife,
        System::{
            Com::{StructuredStorage::PropVariantToGUID, *},
            Variant::{VT_UI1, VT_UI4},
        },
        UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY},
    },
};
use windows_sys::core::w;

#[derive(Default)]
pub struct Devices {
    pending: Arc<Mutex<Option<String>>>,
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Devices {
    pub fn poll(&mut self) -> Option<String> {
        if self.stop.is_none() {
            let (stop, quit) = mpsc::channel();
            self.stop = Some(stop);
            let pending = self.pending.clone();
            self.worker = thread::Builder::new()
                .name("audio-devices".into())
                .spawn(move || unsafe {
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                        watch(quit, &pending);
                        CoUninitialize();
                    }
                })
                .ok();
        }
        // A paused UI should receive the latest value, not replay a volume drag.
        self.pending.try_lock().ok()?.take()
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn watch(quit: mpsc::Receiver<()>, pending: &Mutex<Option<String>>) {
    let mut audio: Option<IMMDeviceEnumerator> = None;
    let mut output = Output::default();
    let mut headsets = None;
    let mut next_scan = Instant::now();
    let mut next_battery = next_scan;
    loop {
        let now = Instant::now();
        let mut notice = None;
        if now >= next_scan {
            next_scan = now + Duration::from_secs(1);
            if audio.is_none() {
                audio = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() };
            }
            if let Some(devices) = &audio {
                match output.refresh(devices) {
                    Ok(change) => {
                        let due = now >= next_battery;
                        if let Ok(event) = scan_headsets(devices, &mut headsets, due) {
                            notice = event;
                            if due {
                                next_battery = now + Duration::from_secs(60);
                            }
                        }
                        // A new headset often becomes the default in the same scan.
                        notice = notice.or(change);
                    }
                    Err(_) => {
                        output.master = None;
                        audio = None;
                    }
                }
            }
        }
        let level = output.sample();
        if let Some(text) = notice.or(level) {
            if let Ok(mut slot) = pending.lock() {
                *slot = Some(text);
            }
        }
        if !matches!(
            quit.recv_timeout(Duration::from_millis(150)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return;
        }
    }
}

fn endpoint_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let id = device.GetId()?;
        let value = String::from_utf16_lossy(id.as_wide());
        CoTaskMemFree(Some(id.0.cast()));
        Ok(value)
    }
}

fn name(store: &IPropertyStore) -> Option<String> {
    let value = unsafe { store.GetValue(&PKEY_Device_FriendlyName).ok()? }.to_string();
    let mut chars = value.trim().chars().filter(|c| !c.is_control());
    let mut label: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    (!label.is_empty()).then_some(label)
}

#[derive(Default)]
struct Output {
    ready: bool,
    id: Option<String>,
    master: Option<IAudioEndpointVolume>,
    volume: Volume,
}

impl Output {
    fn refresh(&mut self, devices: &IMMDeviceEnumerator) -> Result<Option<String>> {
        let device = match unsafe { devices.GetDefaultAudioEndpoint(eRender, eMultimedia) } {
            Ok(device) => Some(device),
            Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => None,
            Err(err) => return Err(err),
        };
        let id = device.as_ref().map(endpoint_id).transpose()?;
        let changed = self.id != id;
        if changed {
            self.id = id;
            self.master = None;
            self.volume = Volume::default();
        }
        if self.master.is_none() {
            self.master = device
                .as_ref()
                .and_then(|d| unsafe { d.Activate(CLSCTX_ALL, None).ok() });
        }
        if !std::mem::replace(&mut self.ready, true) || !changed {
            return Ok(None);
        }
        Ok(Some(match device {
            None => "Нет аудиовыхода".into(),
            Some(d) => unsafe { d.OpenPropertyStore(STGM_READ) }
                .ok()
                .and_then(|s| name(&s))
                .map_or_else(|| "Аудиовыход изменён".into(), |n| format!("Вывод: {n}")),
        }))
    }

    fn sample(&mut self) -> Option<String> {
        let master = self.master.as_ref()?;
        let sample = unsafe { (master.GetMasterVolumeLevelScalar(), master.GetMute()) };
        let (Ok(level), Ok(mute)) = sample else {
            self.master = None;
            return None;
        };
        if !(0.0..=1.0).contains(&level) {
            return None;
        }
        self.volume
            .update((level * 100.).round() as u8, mute.as_bool())
    }
}

#[derive(Default)]
struct Volume {
    last: Option<(u8, bool)>,
    shown: Option<(u8, bool)>,
}

impl Volume {
    fn update(&mut self, percent: u8, muted: bool) -> Option<String> {
        let level = (percent, muted);
        // Require two equal samples; ignore startup and a drag back to the original value.
        if self.last.replace(level) != Some(level) {
            self.shown.get_or_insert(level);
            return None;
        }
        if self.shown.replace(level) == Some(level) {
            return None;
        }
        let action = if muted {
            "Без звука"
        } else {
            "Громкость"
        };
        Some(format!("{action} · {percent}%"))
    }
}

// Stereo and hands-free profiles may expose two endpoints for one physical headset.
#[derive(PartialEq, Eq, Hash)]
enum HeadsetId {
    Container(GUID),
    Endpoint(String),
}

#[derive(Default, Clone, Copy)]
struct Charge {
    warned: bool,
}

impl Charge {
    fn alert(&mut self, percent: Option<u8>) -> bool {
        match percent {
            Some(0..=20) => !std::mem::replace(&mut self.warned, true),
            Some(25..=100) => {
                self.warned = false;
                false
            }
            _ => false,
        }
    }
}

fn scan_headsets(
    devices: &IMMDeviceEnumerator,
    previous: &mut Option<HashMap<HeadsetId, Charge>>,
    due: bool,
) -> Result<Option<String>> {
    let mut active = HashMap::new();
    let mut notice = None;
    unsafe {
        let list = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..list.GetCount()? {
            let device = list.Item(i)?;
            let store = device.OpenPropertyStore(STGM_READ)?;
            let form = store.GetValue(&PKEY_AudioEndpoint_FormFactor)?;
            let Ok(form) = u32::try_from(&form) else {
                continue;
            };
            if form != Headset.0 as u32 && form != Headphones.0 as u32 {
                continue;
            }
            let id = match container(&store) {
                Some(c) => HeadsetId::Container(c),
                None => HeadsetId::Endpoint(endpoint_id(&device)?),
            };
            if active.contains_key(&id) {
                continue;
            }
            let old = previous.as_ref().and_then(|map| map.get(&id));
            let mut charge = old.copied().unwrap_or_default();
            if due || old.is_none() {
                let percent = battery(&store, &id);
                let low = charge.alert(percent);
                if low || (previous.is_some() && old.is_none()) {
                    let label = name(&store).unwrap_or_else(|| "Наушники".into());
                    notice = Some(match percent {
                        Some(p) if low => format!("Мало заряда: {p}% · {label}"),
                        Some(p) => format!("Подключено: {label} · {p}%"),
                        None => format!("Подключено: {label}"),
                    });
                }
            }
            active.insert(id, charge);
        }
    }
    // Never interpret a failed enumeration as a disconnect/reconnect cycle.
    *previous = Some(active);
    Ok(notice)
}

fn container(store: &IPropertyStore) -> Option<GUID> {
    let id = unsafe {
        store
            .GetValue(&PKEY_Device_ContainerId)
            .and_then(|v| PropVariantToGUID(&v))
            .ok()
    }
    .or_else(|| {
        let instance = unsafe { store.GetValue(&PKEY_Device_InstanceId).ok()? }.to_string();
        if instance.is_empty() {
            return None;
        }
        let wide: Vec<_> = instance.encode_utf16().chain([0]).collect();
        node_container(node(&wide)?)
    })?;
    // The local computer's shared container does not identify a peripheral.
    (id != GUID::zeroed() && id != GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff))
        .then_some(id)
}

fn battery(store: &IPropertyStore, id: &HeadsetId) -> Option<u8> {
    if let Ok(value) = unsafe { store.GetValue(&PKEY_Devices_BatteryLife) } {
        // Don't coerce VT_EMPTY (missing) or a string to a percentage.
        let kind = unsafe { value.as_raw().Anonymous.Anonymous.vt };
        if kind == VT_UI1.0 || kind == VT_UI4.0 {
            if let Ok(p @ 0..=100) = u32::try_from(&value) {
                return Some(p as u8);
            }
        }
    }
    let HeadsetId::Container(target) = id else {
        return None;
    };
    // Bluetooth drivers often publish the charge on a sibling PnP node, not MMDevice.
    const BT_BATTERY: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
        pid: 2,
    };
    const FLAGS: u32 = 0x101; // CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT
    for bus in [w!("BTHENUM"), w!("BTHLE"), w!("BTHLEDEVICE")] {
        let mut size = 0;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut size, bus, FLAGS) } != 0 || size < 2 {
            continue;
        }
        let mut list = vec![0u16; size as usize];
        if unsafe { CM_Get_Device_ID_ListW(bus, list.as_mut_ptr(), size, FLAGS) } != 0 {
            continue;
        }
        for instance in list.split_inclusive(|c| *c == 0) {
            let Some(dev) = node(instance) else { continue };
            if node_container(dev).as_ref() != Some(target) {
                continue;
            }
            for key in [BT_BATTERY, PKEY_Devices_BatteryLife] {
                if let Some([p @ 0..=100]) = property::<1>(dev, &key, DEVPROP_TYPE_BYTE) {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn node(instance: &[u16]) -> Option<u32> {
    if instance.len() < 2 || instance.last() != Some(&0) {
        return None;
    }
    let mut dev = 0;
    (unsafe { CM_Locate_DevNodeW(&mut dev, instance.as_ptr(), 0) } == 0).then_some(dev)
}

fn node_container(dev: u32) -> Option<GUID> {
    let bytes: [u8; 16] = property(dev, &PKEY_Device_ContainerId, DEVPROP_TYPE_GUID)?;
    // DEVPROP_TYPE_GUID uses native GUID layout; the byte buffer may be unaligned.
    Some(unsafe { bytes.as_ptr().cast::<GUID>().read_unaligned() })
}

fn property<const N: usize>(dev: u32, key: &PROPERTYKEY, expected: u32) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut size = N as u32;
    let mut kind = 0;
    let status =
        unsafe { CM_Get_DevNode_PropertyW(dev, key, &mut kind, bytes.as_mut_ptr(), &mut size, 0) };
    (status == 0 && kind == expected && size == N as u32).then_some(bytes)
}

// cfgmgr32.h: DEVPROPKEY has the same GUID + DWORD layout as PROPERTYKEY.
const DEVPROP_TYPE_BYTE: u32 = 3;
const DEVPROP_TYPE_GUID: u32 = 13;

#[link(name = "cfgmgr32")]
extern "system" {
    fn CM_Get_Device_ID_List_SizeW(size: *mut u32, filter: *const u16, flags: u32) -> u32;
    fn CM_Get_Device_ID_ListW(filter: *const u16, buf: *mut u16, len: u32, flags: u32) -> u32;
    fn CM_Locate_DevNodeW(dev: *mut u32, id: *const u16, flags: u32) -> u32;
    fn CM_Get_DevNode_PropertyW(
        dev: u32,
        key: *const PROPERTYKEY,
        kind: *mut u32,
        buf: *mut u8,
        size: *mut u32,
        flags: u32,
    ) -> u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_settles_without_startup_or_drag_spam() {
        let mut v = Volume::default();
        for percent in [40, 40, 42, 48, 40, 40, 53] {
            assert_eq!(v.update(percent, false), None);
        }
        assert_eq!(v.update(53, false).as_deref(), Some("Громкость · 53%"));
        assert_eq!(v.update(53, false), None);
        assert_eq!(v.update(53, true), None);
        assert_eq!(v.update(53, true).as_deref(), Some("Без звука · 53%"));
        assert_eq!(v.update(53, false), None);
        assert_eq!(v.update(53, false).as_deref(), Some("Громкость · 53%"));
    }

    #[test]
    fn low_charge_requires_a_real_reading_and_rearms_after_recovery() {
        let mut c = Charge::default();
        assert!(!c.alert(None));
        assert!(c.alert(Some(20)));
        for reading in [None, Some(21), Some(255), Some(18), Some(0)] {
            assert!(!c.alert(reading));
        }
        assert!(!c.alert(Some(25)));
        assert!(c.alert(Some(0)));
    }
}
