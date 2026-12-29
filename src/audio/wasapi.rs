//! Resolve the playback endpoint and speaker mask on the device-opening worker.

use super::{
    AudioOutputError,
    output_layout::{WASAPI_ENDPOINT, select_wasapi_device},
};
use cpal::traits::HostTrait;
use windows::Win32::{
    Media::{
        Audio::{IAudioClient, IMMDevice, WAVEFORMATEX, WAVEFORMATEXTENSIBLE},
        KernelStreaming::WAVE_FORMAT_EXTENSIBLE,
    },
    System::Com::{CLSCTX_ALL, CoIncrementMTAUsage, CoTaskMemFree},
};

/// CPAL initializes COM on the thread that opens a device, and that thread
/// ends right after handing the device over. Hold one apartment for the
/// whole process, so COM stays loaded for the threads that go on to play
/// and close the device.
fn keep_com_alive() {
    static APARTMENT: std::sync::Once = std::sync::Once::new();
    APARTMENT.call_once(|| {
        // SAFETY: the call takes no arguments. Its usage count is never
        // released, so the apartment outlives every device.
        if let Err(error) = unsafe { CoIncrementMTAUsage() } {
            crate::log!("Could not keep COM initialized for audio: {error}");
        }
    });
}

pub(super) fn output_device(host: &cpal::Host) -> Result<cpal::Device, AudioOutputError> {
    keep_com_alive();
    // This query initializes CPAL's thread-local COM apartment, even when
    // the enumerator was created by another player. It opens no streams.
    let default = host.default_output_device();
    let requested = std::env::var_os(WASAPI_ENDPOINT);
    select_wasapi_device(requested.as_deref(), default, |id| {
        // CPAL 0.18.2 device_by_id searches capture devices too and its
        // WASAPI Device::id leaves GetId strings allocated on each retry.
        // Enumerate only outputs and release each ID in endpoint_id.
        let mut outputs = host.output_devices().map_err(|error| {
            AudioOutputError::DeviceConfig(format!(
                "Cannot enumerate outputs for {WASAPI_ENDPOINT}. {error}"
            ))
        })?;
        Ok(outputs.find(|device| {
            endpoint(device)
                .and_then(|device| endpoint_id(&device))
                .is_some_and(|raw| raw.into_iter().eq(id.encode_utf16()))
        }))
    })
}

pub(super) fn endpoint(device: &cpal::Device) -> Option<IMMDevice> {
    // For a default device CPAL initializes COM on this thread, then
    // resolves the current eConsole endpoint on each call.
    let cpal::platform::DeviceInner::Wasapi(wasapi) = device.as_inner();
    wasapi.immdevice()
}

pub(super) fn endpoint_id(endpoint: &IMMDevice) -> Option<Vec<u16>> {
    // SAFETY: GetId returns an opaque, nul-terminated UTF-16 identifier.
    // Preserve its code units and release the COM allocation after copying.
    unsafe {
        let raw = endpoint.GetId().ok()?;
        if raw.is_null() {
            return None;
        }
        let id = raw.as_wide().to_vec();
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        (!id.is_empty()).then_some(id)
    }
}

pub(super) fn mix_layout(endpoint: &IMMDevice) -> Option<(Vec<u16>, u16, u32)> {
    let id = endpoint_id(endpoint)?;
    // SAFETY: CPAL initialized this thread's COM apartment when we queried
    // default_output_config. The endpoint and client stay on that thread.
    // GetMixFormat returns a CoTaskMem allocation owned by the caller.
    unsafe {
        let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None).ok()?;
        let raw = client.GetMixFormat().ok()?;
        let layout = parse_mix_format(raw);
        CoTaskMemFree(Some(raw.cast()));
        layout.map(|(channels, mask)| (id, channels, mask))
    }
}

/// # Safety
/// A non-null pointer must point to a WAVEFORMATEX followed by cbSize bytes.
unsafe fn parse_mix_format(raw: *const WAVEFORMATEX) -> Option<(u16, u32)> {
    // SAFETY: The caller guarantees a live header for a non-null pointer.
    let header = unsafe { raw.as_ref()? };
    if u32::from(header.wFormatTag) != WAVE_FORMAT_EXTENSIBLE
        || usize::from(header.cbSize)
            < size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()
    {
        return None;
    }
    // SAFETY: Both structures are packed. The tag and extension size checked
    // above make the channel mask field available for a by-value read.
    let mask = unsafe { (*raw.cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask };
    Some((header.nChannels, mask))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_extensible_mix_format_has_a_channel_mask() {
        let mut format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: 6,
                cbSize: 22,
                ..Default::default()
            },
            dwChannelMask: 0x60f,
            ..Default::default()
        };
        // SAFETY: Each header points to this complete, live test format.
        unsafe {
            assert_eq!(parse_mix_format(&raw const format.Format), Some((6, 0x60f)));
            format.Format.cbSize = 21;
            assert_eq!(parse_mix_format(&raw const format.Format), None);
            format.Format.cbSize = 22;
            format.Format.wFormatTag = 1; // WAVE_FORMAT_PCM
            assert_eq!(parse_mix_format(&raw const format.Format), None);
            assert_eq!(parse_mix_format(std::ptr::null()), None);
        }
    }
}
