//! The input devices the system lists and their names.

use std::panic::{AssertUnwindSafe, catch_unwind};

use cpal::DeviceDescription;
use cpal::traits::{DeviceTrait, HostTrait};

use super::AudioError;

/// The name `describe` reads from a device; `None` when the device cannot give one, as when it has
/// just disappeared.
pub(super) fn readable_name(
    describe: impl FnOnce() -> Result<DeviceDescription, cpal::Error>,
) -> Option<String> {
    // On Windows cpal panics instead of returning an error when the device is gone. Unwind safe:
    // nothing `describe` leaves half done is used afterwards.
    catch_unwind(AssertUnwindSafe(describe))
        .ok()?
        .ok()
        .map(|description| description.name().to_owned())
}

/// The names of the input devices, each once, in the order the system lists them. A device without
/// a readable name is left out.
///
/// # Errors
///
/// [`AudioError::OpenFailed`] when the system cannot list its devices.
pub fn list_microphones() -> Result<Vec<String>, AudioError> {
    let devices = cpal::default_host()
        .input_devices()
        .map_err(AudioError::from_open)?;
    let mut names: Vec<String> = Vec::new();
    for name in devices.filter_map(|device| readable_name(|| device.description())) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The item named `name`, never another one.
pub(super) fn named<T>(
    items: impl IntoIterator<Item = (String, T)>,
    name: &str,
) -> Result<T, AudioError> {
    items
        .into_iter()
        .find_map(|(known, item)| (known == name).then_some(item))
        .ok_or_else(|| AudioError::DeviceMissing(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use cpal::ErrorKind;

    use super::*;

    #[test]
    fn a_device_that_disappeared_has_no_readable_name() {
        let named = cpal::DeviceDescriptionBuilder::new("USB Mic").build();
        assert_eq!(readable_name(|| Ok(named)).as_deref(), Some("USB Mic"));
        let gone = cpal::Error::new(ErrorKind::DeviceNotAvailable);
        assert_eq!(readable_name(|| Err(gone)), None);
        assert_eq!(readable_name(|| panic!("no property store")), None);
    }

    #[test]
    fn a_chosen_device_is_found_by_name_and_never_replaced() {
        let devices = || vec![("default".to_owned(), 1), ("USB Mic".to_owned(), 2)];
        assert_eq!(named(devices(), "USB Mic"), Ok(2));
        assert_eq!(
            named(devices(), "Headset"),
            Err(AudioError::DeviceMissing("Headset".to_owned()))
        );
    }
}
