//! What this device is called in its group.
//!
//! The name comes from the first of these that has one:
//!
//! 1. the name the owner chose (`[device] name` in `machine.toml`, set by "Rename this device"),
//! 2. the device name of the system: on Android `Settings.Global` `device_name` (Settings, About
//!    tablet, Device name), then `Settings.Secure` `bluetooth_name`,
//! 3. the make and model (`Build.MANUFACTURER` and `Build.MODEL`),
//! 4. the computer name (`COMPUTERNAME` on Windows, `HOSTNAME` or `HOST` elsewhere), in lower case,
//! 5. the form factor: `tablet` on Android, `device` elsewhere.
//!
//! The Android part is read through JNI by `taco-platform-android`; here it is the trait
//! [`SystemNames`], so the choice is tested without a device. The app installs the reader once at
//! start ([`install`]); [`device_name`] is what the rest of the code asks.

use std::sync::{Mutex, OnceLock};

/// What the system knows about this device's name. Every answer may be missing or empty.
pub trait SystemNames: Send + Sync {
    /// `Settings.Global` `device_name`.
    fn device_name(&self) -> Option<String>;
    /// `Settings.Secure` `bluetooth_name`.
    fn bluetooth_name(&self) -> Option<String>;
    /// `Build.MANUFACTURER`.
    fn manufacturer(&self) -> Option<String>;
    /// `Build.MODEL`.
    fn model(&self) -> Option<String>;
}

/// Names that were read once, for a reader that cannot be kept (JNI) and for tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticNames {
    pub device_name: Option<String>,
    pub bluetooth_name: Option<String>,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
}

impl SystemNames for StaticNames {
    fn device_name(&self) -> Option<String> {
        self.device_name.clone()
    }
    fn bluetooth_name(&self) -> Option<String> {
        self.bluetooth_name.clone()
    }
    fn manufacturer(&self) -> Option<String> {
        self.manufacturer.clone()
    }
    fn model(&self) -> Option<String> {
        self.model.clone()
    }
}

fn present(name: Option<String>) -> Option<String> {
    name.map(|n| taco_identity::clean_name(&n)).filter(|n| !n.is_empty())
}

/// "Samsung SM-X200" from `samsung` and `SM-X200`; the make is not repeated when the model starts
/// with it (`Xiaomi 23073RPBFL` stays as it is, `Pixel Tablet` by `Google` gets the make).
pub fn make_and_model(manufacturer: Option<&str>, model: Option<&str>) -> Option<String> {
    let model = model.map(str::trim).filter(|m| !m.is_empty());
    let make = manufacturer.map(str::trim).filter(|m| !m.is_empty());
    match (make, model) {
        (_, None) => None,
        (None, Some(model)) => Some(model.to_owned()),
        (Some(make), Some(model)) => {
            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                return Some(model.to_owned());
            }
            let mut chars = make.chars();
            let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
            Some(format!("{first}{} {model}", chars.as_str()))
        }
    }
}

/// The choice itself. `computer` is the computer name as the environment gave it.
pub fn choose(
    chosen: Option<&str>,
    system: Option<&dyn SystemNames>,
    computer: Option<&str>,
    form_factor: &str,
) -> String {
    if let Some(name) = present(chosen.map(str::to_owned)) {
        return name;
    }
    if let Some(system) = system {
        if let Some(name) = present(system.device_name()).or_else(|| present(system.bluetooth_name())) {
            return name;
        }
        if let Some(name) = present(make_and_model(system.manufacturer().as_deref(), system.model().as_deref())) {
            return name;
        }
    }
    if let Some(name) = present(computer.map(str::to_lowercase)) {
        return name;
    }
    form_factor.to_owned()
}

static SYSTEM: OnceLock<Box<dyn SystemNames>> = OnceLock::new();
static CHOSEN: Mutex<Option<String>> = Mutex::new(None);

/// Installs the reader of the system's names. The first call counts.
pub fn install(system: Box<dyn SystemNames>) {
    let _ = SYSTEM.set(system);
}

/// The name the owner chose, from the settings; `None` takes it back.
pub fn set_chosen(name: Option<String>) {
    *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = name;
}

/// The computer name from the environment.
pub fn computer_name() -> Option<String> {
    ["COMPUTERNAME", "HOSTNAME", "HOST"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
}

/// The name of this device now.
pub fn device_name() -> String {
    let chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let form_factor = if cfg!(target_os = "android") { "tablet" } else { "device" };
    choose(chosen.as_deref(), SYSTEM.get().map(|b| b.as_ref()), computer_name().as_deref(), form_factor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(device: &str, bluetooth: &str, make: &str, model: &str) -> StaticNames {
        let some = |s: &str| Some(s.to_owned());
        StaticNames {
            device_name: some(device),
            bluetooth_name: some(bluetooth),
            manufacturer: some(make),
            model: some(model),
        }
    }

    fn pick(chosen: Option<&str>, s: &StaticNames, computer: Option<&str>) -> String {
        choose(chosen, Some(s), computer, "tablet")
    }

    #[test]
    fn the_owner_wins_then_the_device_name_then_bluetooth_then_make_and_model() {
        let all = names("Fake Tab A", "fake-bt", "fakecorp", "FT-100");
        assert_eq!(pick(Some("Mine"), &all, None), "Mine");
        assert_eq!(pick(None, &all, None), "Fake Tab A");
        let no_device = StaticNames { device_name: None, ..all.clone() };
        assert_eq!(pick(None, &no_device, None), "fake-bt");
        let blank = StaticNames { device_name: Some("  ".into()), bluetooth_name: Some(String::new()), ..all.clone() };
        assert_eq!(pick(None, &blank, None), "Fakecorp FT-100");
    }

    #[test]
    fn make_is_not_repeated_and_a_missing_make_is_fine() {
        assert_eq!(make_and_model(Some("Fakecorp"), Some("Fakecorp X1")).as_deref(), Some("Fakecorp X1"));
        assert_eq!(make_and_model(None, Some("X1")).as_deref(), Some("X1"));
        assert_eq!(make_and_model(Some("fakecorp"), None), None);
        assert_eq!(make_and_model(Some("fakecorp"), Some("X1")).as_deref(), Some("Fakecorp X1"));
    }

    #[test]
    fn without_android_facts_the_computer_name_then_the_form_factor_decide() {
        let none = StaticNames::default();
        assert_eq!(pick(None, &none, Some("LAPTOP-FAKE1")), "laptop-fake1");
        assert_eq!(pick(None, &none, None), "tablet");
        assert_eq!(choose(None, None, Some("DESK-FAKE"), "device"), "desk-fake");
        assert_eq!(choose(None, None, None, "device"), "device");
    }

    #[test]
    fn names_are_cleaned_like_the_group_does() {
        let s = names(" Fake\u{7} Tab ", "", "", "");
        assert_eq!(pick(None, &s, None), "Fake Tab");
    }
}
