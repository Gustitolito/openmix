//! Locale scope for desktop presentation. No UI state is shared between studios.
//! Hosts that draw outside `StudioApp::show` can establish their own nested scope.
use std::cell::Cell;
use std::sync::LazyLock;

use openmix_i18n::{Locale, Message};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Language {
    pub system: Locale,
    pub preference: Option<Locale>,
    pub pseudo: bool,
}

impl Language {
    #[cfg(any(feature = "desktop", test))]
    pub fn load(system: Option<&str>, stored: Option<&str>) -> Self {
        Self {
            system: system.map(Locale::detect).unwrap_or_default(),
            // Only persist canonical choices. Unknown values must still follow the OS.
            preference: Locale::ALL
                .into_iter()
                .find(|lang| stored.is_some_and(|tag| lang.tag().eq_ignore_ascii_case(tag.trim()))),
            pseudo: false,
        }
    }

    pub fn effective(self) -> Locale {
        self.preference.unwrap_or(self.system)
    }

    #[cfg(any(feature = "desktop", test))]
    pub fn stored(self) -> &'static str {
        self.preference.map_or("auto", Locale::tag)
    }
}

thread_local! {
    static CURRENT: Cell<(Locale, bool)> = const { Cell::new((Locale::En, false)) };
}

/// Run a render pass, restoring the outer locale even if the pass unwinds.
pub fn with_locale<R>(language: Locale, pseudo: bool, render: impl FnOnce() -> R) -> R {
    struct Restore((Locale, bool));
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }
    let _restore = Restore(CURRENT.replace((language, pseudo)));
    render()
}

/// Effective language of this pass. Outside a pass this is English.
#[must_use]
pub fn locale() -> Locale {
    CURRENT.get().0
}

#[cfg(feature = "desktop")]
pub(crate) fn is_pseudo() -> bool {
    CURRENT.get().1
}

/// Static labels and validated templates. Expanded English is built once, on demand.
#[must_use]
pub fn tr(message: Message) -> &'static str {
    static EXPANDED: LazyLock<Vec<String>> = LazyLock::new(|| {
        Message::ALL
            .iter()
            .map(|&key| expand(Locale::En.text(key)))
            .collect()
    });
    let (lang, pseudo) = CURRENT.get();
    if pseudo {
        &EXPANDED[message as usize]
    } else {
        lang.text(message)
    }
}

/// Substitute once. Arguments may contain braces, user text and arbitrary paths.
#[must_use]
pub fn format(message: Message, arguments: &[(&str, &str)]) -> String {
    if !CURRENT.get().1 {
        return locale().format(message, arguments).unwrap_or_else(|error| {
            tracing::error!(?message, %error, "Invalid message arguments");
            tr(message).to_owned()
        });
    }
    // Expand the template before substituting so user content is never accented.
    let mut tail = tr(message);
    let mut result = String::with_capacity(tail.len());
    while let Some((prefix, rest)) = tail.split_once('{') {
        let (name, after) = rest.split_once('}').expect("validated catalog placeholder");
        let Some((_, value)) = arguments.iter().find(|(key, _)| *key == name) else {
            tracing::error!(?message, name, "Missing pseudo-locale argument");
            return tr(message).to_owned();
        };
        result.push_str(prefix);
        result.push_str(value);
        tail = after;
    }
    result.push_str(tail);
    result
}

fn expand(source: &str) -> String {
    let mut expanded = String::from("[");
    let mut argument = false;
    let count = source.chars().count();
    for ch in source.chars() {
        if ch == '{' {
            argument = true;
        }
        if argument {
            expanded.push(ch);
            argument = ch != '}';
        } else {
            expanded.push(match ch {
                'a' => 'á',
                'e' => 'ë',
                'i' => 'í',
                'o' => 'ö',
                'u' => 'ú',
                'A' => 'Á',
                'E' => 'Ë',
                'I' => 'Í',
                'O' => 'Ö',
                'U' => 'Ú',
                _ => ch,
            });
        }
    }
    expanded.extend(std::iter::repeat_n('á', (count * 3).div_ceil(10)));
    expanded.push(']');
    expanded
}

/// Local decimal separator for displayed measurements only.
pub(crate) fn decimal(number: impl std::fmt::Display, precision: usize) -> String {
    let value = format!("{number:.precision$}");
    match locale() {
        Locale::En => value,
        Locale::Es | Locale::PtBr => value.replace('.', ","),
    }
}

pub(crate) fn shortcut_hint(action: Message, shortcut: &str) -> String {
    format(
        Message::DesktopShortcutHint,
        &[("action", tr(action)), ("shortcut", shortcut)],
    )
}
