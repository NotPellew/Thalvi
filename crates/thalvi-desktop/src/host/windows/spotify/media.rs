//! Spotify's Windows media timeline and process-specific render meter.

#![expect(
    unsafe_code,
    reason = "platform: WinRT and WASAPI use apartment-bound COM interfaces"
)]

use super::super::win32::process_by_pid;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, Endpoints::IAudioMeterInformation,
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{Interface, Result};

use crate::host::spotify::Sample;

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the matching successful RoInitialize ran on this worker before any COM objects.
        unsafe { RoUninitialize() };
    }
}

fn spotify_source(id: &str) -> bool {
    id.eq_ignore_ascii_case("Spotify")
        || id.eq_ignore_ascii_case("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify")
        || id
            .rsplit(['\\', '/'])
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("Spotify.exe"))
}

/// Read one unambiguous Spotify session on the caller's deadline-bounded worker.
pub(super) fn sample() -> Result<Option<Sample>> {
    // SAFETY: this worker is MTA and the guard balances initialization on every exit.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _apartment = Apartment;
    let sessions = Manager::RequestAsync()?.join()?.GetSessions()?;
    let mut found = None;
    for i in 0..sessions.Size()? {
        let session = sessions.GetAt(i)?;
        if spotify_source(&session.SourceAppUserModelId()?.to_string())
            && found.replace(session).is_some()
        {
            return Err(E_FAIL.into());
        }
    }
    let Some(session) = found else {
        return Ok(None);
    };
    let media = session.TryGetMediaPropertiesAsync()?.join()?;
    let playing = session.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing;
    Ok(Some(Sample {
        title: media.Title()?.to_string(),
        artist: media.Artist()?.to_string(),
        playing,
        position: session.GetTimelineProperties()?.Position()?.Duration,
        peak: render_peak()?,
    }))
}

fn render_peak() -> Result<f32> {
    let mut peak = 0.0_f32;
    // SAFETY: all interfaces stay in this initialized apartment and indices come from their collections.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..outputs.GetCount()? {
            let manager: IAudioSessionManager2 = outputs.Item(i)?.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for j in 0..sessions.GetCount()? {
                let session: IAudioSessionControl2 = sessions.GetSession(j)?.cast()?;
                if session.GetState()? == AudioSessionStateActive
                    && process_by_pid(session.GetProcessId()?)
                        .is_some_and(|p| p.identity.executable.eq_ignore_ascii_case("Spotify.exe"))
                {
                    peak = peak.max(session.cast::<IAudioMeterInformation>()?.GetPeakValue()?);
                }
            }
        }
    }
    Ok(peak)
}
