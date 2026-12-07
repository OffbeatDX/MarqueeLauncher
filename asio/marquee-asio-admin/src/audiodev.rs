//! WASAPI render-endpoint enumeration for the audio settings pickers.
//!
//! Mirrors `monitor.rs`: a `snapshot()` of devices plus label builders. Selections
//! are stored by endpoint id (stable); labels are display-only.
//!
//! Note on the loopback: you can only render *to* a render endpoint, so the
//! loopback targets one of these (e.g. "CABLE Input", "Voicemeeter Input") — not
//! a capture/recording device. OBS then captures the paired recording endpoint
//! (CABLE Output) or, for Voicemeeter, the bus you routed that input to (Out B1).

#[derive(Debug, Clone)]
pub struct AudioDev {
    pub id: String,
    pub name: String,
}

/// Active **render** (output) endpoints, default first.
#[cfg(windows)]
pub fn snapshot() -> Vec<AudioDev> {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IMMDeviceCollection, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::StructuredStorage::{PropVariantToStringAlloc, PROPVARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED, STGM_READ,
    };

    // PKEY_Device_FriendlyName {a45c254e-df1c-4efd-8020-67d146a850e0}, pid 14.
    const PKEY_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    // SAFETY: COM is initialized on this thread (and uninitialized on exit if
    // `CoInitializeEx` succeeded); every returned `PWSTR` is freed via
    // `CoTaskMemFree`, and COM interface pointers are released on drop.
    unsafe {
        let coinit = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let must_uninit = coinit.is_ok();

        let mut out = Vec::new();
        let result: windows::core::Result<()> = (|| {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .and_then(|d| d.GetId())
                .ok()
                .and_then(|pw| {
                    let s = pw.to_string().ok();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s
                })
                .unwrap_or_default();

            let collection: IMMDeviceCollection =
                enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..collection.GetCount()? {
                let Ok(device) = collection.Item(i) else {
                    continue;
                };
                let Ok(pw) = device.GetId() else { continue };
                let Some(id) = pw.to_string().ok() else {
                    CoTaskMemFree(Some(pw.0 as *const _));
                    continue;
                };
                CoTaskMemFree(Some(pw.0 as *const _));

                let name = device
                    .OpenPropertyStore(STGM_READ)
                    .and_then(|store| store.GetValue(&PKEY_FRIENDLY_NAME))
                    .ok()
                    .and_then(|v: PROPVARIANT| {
                        PropVariantToStringAlloc(&v).ok().and_then(|pw| {
                            let s = pw.to_string().ok();
                            CoTaskMemFree(Some(pw.0 as *const _));
                            s
                        })
                    })
                    .unwrap_or_else(|| format!("Audio device {}", i + 1));

                let dev = AudioDev { id, name };
                if !default_id.is_empty() && dev.id == default_id {
                    out.insert(0, dev);
                } else {
                    out.push(dev);
                }
            }
            Ok(())
        })();

        if must_uninit {
            CoUninitialize();
        }
        if let Err(e) = result {
            log::warn!("audiodev: enumeration failed: {e}");
        }
        out
    }
}

#[cfg(not(windows))]
pub fn snapshot() -> Vec<AudioDev> {
    Vec::new()
}

/// Dropdown labels for the OBS loopback: `"Off"` then each render/output device.
pub fn mirror_options(devs: &[AudioDev]) -> Vec<String> {
    let mut v = vec!["Off".to_string()];
    v.extend(devs.iter().map(|d| d.name.clone()));
    v
}

/// Map a stored endpoint id to its dropdown index (offset 1 for the fixed first
/// entry); unknown/empty ids fall back to entry 0.
pub fn index_of(devs: &[AudioDev], id: &str) -> i32 {
    if id.is_empty() {
        return 0;
    }
    devs.iter()
        .position(|d| d.id == id)
        .map(|p| p as i32 + 1)
        .unwrap_or(0)
}

/// Map a dropdown index back to the endpoint id ("" for the fixed first entry).
pub fn id_at(devs: &[AudioDev], index: i32) -> String {
    if index <= 0 {
        return String::new();
    }
    devs.get(index as usize - 1)
        .map(|d| d.id.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devs() -> Vec<AudioDev> {
        vec![
            AudioDev {
                id: "id-a".into(),
                name: "Focusrite".into(),
            },
            AudioDev {
                id: "id-b".into(),
                name: "Cable".into(),
            },
        ]
    }

    #[test]
    fn options_have_fixed_first_entry() {
        assert_eq!(mirror_options(&devs())[0], "Off");
        assert_eq!(mirror_options(&devs()).len(), 3);
    }

    #[test]
    fn index_roundtrip() {
        let d = devs();
        assert_eq!(index_of(&d, ""), 0);
        assert_eq!(index_of(&d, "id-b"), 2);
        assert_eq!(index_of(&d, "gone"), 0);
        assert_eq!(id_at(&d, 0), "");
        assert_eq!(id_at(&d, 2), "id-b");
        assert_eq!(id_at(&d, 9), "");
    }
}
