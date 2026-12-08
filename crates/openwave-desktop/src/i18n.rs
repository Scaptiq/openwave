//! Main-thread application text. Never mutates the process environment or C locale.
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use openwave_core::model::{LanguagePreference, UiLanguage};
use std::cell::RefCell;

const ENGLISH: &str = include_str!("../locales/en.ftl");
const GERMAN: &str = include_str!("../locales/de.ftl");

struct Localizer {
    language: UiLanguage,
    selected: FluentBundle<FluentResource>,
    fallback: FluentBundle<FluentResource>,
}

fn bundle(language: UiLanguage) -> FluentBundle<FluentResource> {
    let resource = FluentResource::try_new(
        match language {
            UiLanguage::English => ENGLISH,
            UiLanguage::German => GERMAN,
        }
        .to_owned(),
    )
    .expect("embedded translation catalog must parse");
    let mut bundle = FluentBundle::new(vec![
        language
            .tag()
            .parse::<unic_langid::LanguageIdentifier>()
            .expect("static language tag"),
    ]);
    // Both shipped catalogs are LTR. Preserve existing plain GTK/AT-SPI names
    // without injecting bidi controls around device and user labels.
    bundle.set_use_isolating(false);
    bundle
        .add_resource(resource)
        .expect("embedded translation IDs must be unique");
    bundle
}

impl Localizer {
    fn new(language: UiLanguage) -> Self {
        Self {
            language,
            selected: bundle(language),
            fallback: bundle(UiLanguage::English),
        }
    }
    fn text(&self, id: &str, values: &[(&str, &str)]) -> String {
        let mut args = FluentArgs::new();
        for (key, value) in values {
            args.set(*key, *value);
        }
        for bundle in [&self.selected, &self.fallback] {
            if let Some(pattern) = bundle.get_message(id).and_then(|message| message.value()) {
                let mut errors = Vec::new();
                let text = bundle.format_pattern(pattern, Some(&args), &mut errors);
                if errors.is_empty() {
                    return text.into_owned();
                }
                log::warn!("Translation {id} could not be formatted: {errors:?}");
            }
        }
        log::warn!("Missing application translation: {id}");
        id.to_owned()
    }
}

thread_local! {
    static LOCALIZER: RefCell<Localizer> = RefCell::new(Localizer::new(UiLanguage::English));
}

pub fn current() -> UiLanguage {
    LOCALIZER.with(|localizer| localizer.borrow().language)
}

/// Called only on GTK's owning thread. Returns whether presentation must be rebuilt.
pub fn select(preference: LanguagePreference) -> bool {
    let names = glib::language_names();
    set_language(preference.resolve(names.iter().map(|name| name.as_str())))
}

pub fn set_language(language: UiLanguage) -> bool {
    LOCALIZER.with(|localizer| {
        if localizer.borrow().language == language {
            return false;
        }
        *localizer.borrow_mut() = Localizer::new(language);
        true
    })
}

pub fn tr(id: &str) -> String {
    tr_args(id, &[])
}

pub fn tr_args(id: &str, values: &[(&str, &str)]) -> String {
    LOCALIZER.with(|localizer| localizer.borrow().text(id, values))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn keys(resource: &str) -> BTreeSet<&str> {
        resource
            .lines()
            .filter(|line| !line.starts_with([' ', '\t', '#']))
            .filter_map(|line| line.split_once(" = ").map(|(key, _)| key))
            .collect()
    }

    #[test]
    fn embedded_catalogs_have_matching_keys_and_resolve_without_errors() {
        assert_eq!(keys(ENGLISH), keys(GERMAN));
        let arguments: BTreeSet<_> = [ENGLISH, GERMAN]
            .into_iter()
            .flat_map(|catalog| {
                catalog.split('$').skip(1).map(|suffix| {
                    suffix
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                        .next()
                        .unwrap()
                })
            })
            .filter(|name| !name.is_empty())
            .collect();
        let mut argument_usage = Vec::new();
        for language in [UiLanguage::English, UiLanguage::German] {
            let localizer = Localizer::new(language);
            let mut used = std::collections::BTreeMap::new();
            for key in keys(ENGLISH) {
                let message = localizer
                    .selected
                    .get_message(key)
                    .expect("message must exist in the selected catalog");
                let pattern = message.value().expect("message value");
                let mut args = FluentArgs::new();
                for argument in &arguments {
                    args.set(*argument, "value");
                }
                let mut errors = Vec::new();
                let result = localizer
                    .selected
                    .format_pattern(pattern, Some(&args), &mut errors);
                assert!(
                    errors.is_empty(),
                    "invalid {language:?} message {key}: {errors:?}"
                );
                assert!(!result.is_empty(), "empty message {key}");
                // Omitting each known runtime argument verifies both catalogs
                // require the same variables, even when a translator drops one.
                let mut required = BTreeSet::new();
                for omitted in &arguments {
                    let mut args = FluentArgs::new();
                    for argument in &arguments {
                        if argument != omitted {
                            args.set(*argument, "value");
                        }
                    }
                    let mut errors = Vec::new();
                    let _ = localizer
                        .selected
                        .format_pattern(pattern, Some(&args), &mut errors);
                    if !errors.is_empty() {
                        required.insert(omitted);
                    }
                }
                used.insert(key, required);
            }
            argument_usage.push(used);
        }
        assert_eq!(argument_usage[0], argument_usage[1]);
    }

    #[test]
    fn selecting_language_changes_text_without_changing_user_values() {
        let previous = current();
        set_language(UiLanguage::German);
        assert_eq!(tr("settings-language"), "Sprache");
        let user = "Personal Mix / 私の音";
        assert!(tr_args("tray-selected", &[("name", user), ("detail", "Live")]).contains(user));
        set_language(UiLanguage::English);
        assert_eq!(tr("settings-language"), "Language");
        set_language(previous);
    }
}
