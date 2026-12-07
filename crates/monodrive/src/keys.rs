//! Shortcuts are written as macOS has them. Linux's desktops keep Super for
//! the compositor and use Control where macOS uses ⌘, so there ⌘ becomes
//! Control and macOS's own Control becomes Alt, with Shift added when Alt is
//! already taken. A Control shortcut on a letter, an editing key on macOS,
//! would take a Linux ⌘ shortcut's place, so it's left out there.

use gpui::{App, KeyBinding};

/// Binds `bindings`, written as macOS has them, as this platform's keys.
pub fn bind(cx: &mut App, bindings: impl IntoIterator<Item = KeyBinding>) {
    #[cfg(any(target_os = "macos", test))]
    cx.bind_keys(bindings);
    #[cfg(not(any(target_os = "macos", test)))]
    {
        let native: Vec<KeyBinding> = bindings
            .into_iter()
            .filter_map(|binding| native(&binding, cx))
            .collect();
        cx.bind_keys(native);
    }
}

#[cfg(not(any(target_os = "macos", test)))]
fn native(binding: &KeyBinding, cx: &App) -> Option<KeyBinding> {
    let strokes: Option<Vec<String>> = binding
        .keystrokes()
        .iter()
        .map(|stroke| {
            let inner = stroke.inner();
            let modifiers = modifiers(inner.modifiers, &inner.key)?;
            Some(
                gpui::Keystroke {
                    modifiers,
                    ..inner.clone()
                }
                .unparse(gpui::OperatingSystem::Linux),
            )
        })
        .collect();
    KeyBinding::load(
        &strokes?.join(" "),
        binding.action().boxed_clone(),
        binding.predicate(),
        false,
        None,
        cx,
    )
    .ok()
}

/// What a macOS shortcut's modifiers are on Linux, or `None` for one left out.
pub fn modifiers(mac: gpui::Modifiers, key: &str) -> Option<gpui::Modifiers> {
    if cfg!(target_os = "macos") {
        return Some(mac);
    }
    if mac.platform {
        return Some(gpui::Modifiers {
            control: true,
            alt: mac.alt || mac.control,
            shift: mac.shift || (mac.alt && mac.control),
            platform: false,
            function: mac.function,
        });
    }
    let letter = key.len() == 1 && key.chars().all(|c| c.is_ascii_alphabetic());
    (!(mac.control && letter)).then_some(mac)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    #[cfg(target_os = "linux")]
    #[test]
    fn command_becomes_control_and_control_becomes_alt() {
        let mac = |control, alt, shift, platform| Modifiers {
            control,
            alt,
            shift,
            platform,
            function: false,
        };
        assert_eq!(
            modifiers(mac(false, false, false, true), "c"),
            Some(mac(true, false, false, false))
        );
        assert_eq!(
            modifiers(mac(true, false, false, true), "o"),
            Some(mac(true, true, false, false))
        );
        assert_eq!(
            modifiers(mac(true, true, false, true), "3"),
            Some(mac(true, true, true, false))
        );
        assert_eq!(modifiers(mac(true, false, false, false), "a"), None);
        assert_eq!(
            modifiers(mac(true, false, false, false), "tab"),
            Some(mac(true, false, false, false))
        );
    }
}
