#[path = "../src/catalog_validation.rs"]
mod catalog_validation;
#[path = "../src/template.rs"]
mod template;

use catalog_validation::{parse_catalog, validate_translation};
use openmix_i18n::{FormatError, Locale, Message};

#[test]
fn i18n_completeness() {
    let reference = parse_catalog(Locale::En.catalog_json()).unwrap();
    for locale in Locale::ALL {
        let catalog = parse_catalog(locale.catalog_json()).unwrap();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("locales")
            .join(format!("{}.json", locale.tag()));
        let source = std::fs::read_to_string(path).unwrap();
        assert_eq!(catalog, parse_catalog(&source).unwrap(), "{}", locale.tag());
        validate_translation(&reference, &catalog).unwrap();
        assert_eq!(catalog.len(), Message::ALL.len());
        for &message in Message::ALL {
            assert_eq!(catalog[message.key()], locale.text(message));
        }
    }
}

#[test]
fn rejects_invalid_catalog_entries() {
    for (source, expected) in [
        (r#"{"preview":"A","preview":"B"}"#, "duplicate message key"),
        (
            r#"{"preview":"A","previe\u0077":"B"}"#,
            "duplicate message key",
        ),
        (r#"{"":"A"}"#, "invalid message key"),
        (r#"{"Preview":"A"}"#, "invalid message key"),
        (r#"{"not-a-message":"A"}"#, "invalid message key"),
        (r#"{"preview":" "}"#, "empty message"),
        (r#"{"preview":42}"#, "expected a string"),
        (r#"{"preview":{"label":"Preview"}}"#, "expected a string"),
        (r#"{"preview":"A""#, "EOF"),
        (r#"{"preview":"A"} {}"#, "trailing characters"),
        (r"{}", "empty catalog"),
    ] {
        let error = parse_catalog(source).unwrap_err();
        assert!(error.contains(expected), "{source}: {error}");
    }
}

#[test]
fn rejects_missing_or_extra_messages() {
    let reference = parse_catalog(r#"{"preview":"Preview","program":"Program"}"#).unwrap();
    for (source, expected) in [
        (r#"{"preview":"Previa"}"#, "missing message key \"program\""),
        (
            r#"{"preview":"Previa","program":"Programa","extra":"Extra"}"#,
            "extra message key \"extra\"",
        ),
    ] {
        let catalog = parse_catalog(source).unwrap();
        let error = validate_translation(&reference, &catalog).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn rejects_unsafe_placeholder_syntax_and_mismatches() {
    for token in [
        "{", "}", "{}", "{0name}", "{{name}}", "{a-b}", "{ a }", "{café}",
    ] {
        let source = format!(r#"{{"preview":"{token}"}}"#);
        let error = parse_catalog(&source).unwrap_err();
        assert!(
            error.contains("brace") || error.contains("placeholder"),
            "{error}"
        );
    }

    let reference = parse_catalog(r#"{"preview":"{input} ({slot})"}"#).unwrap();
    let reordered = parse_catalog(r#"{"preview":"{slot}: {input}"}"#).unwrap();
    validate_translation(&reference, &reordered).unwrap();
    for source in [
        r#"{"preview":"{input}"}"#,
        r#"{"preview":"{input} ({number})"}"#,
        r#"{"preview":"{input} ({slot}) {name}"}"#,
        r#"{"preview":"{input} ({slot}) {input}"}"#,
    ] {
        let translation = parse_catalog(source).unwrap();
        let error = validate_translation(&reference, &translation).unwrap_err();
        assert!(error.contains("placeholder mismatch"), "{error}");
    }
}

#[test]
fn formats_named_arguments_without_expanding_values() {
    let arguments = [("shortcut", "F1"), ("transition", "{shortcut}")];
    for (locale, expected) in [
        (Locale::En, "Trigger {shortcut} (F1)"),
        (Locale::PtBr, "Acionar {shortcut} (F1)"),
        (Locale::Es, "Activar {shortcut} (F1)"),
    ] {
        let message = Message::TransitionShortcut;
        assert_eq!(locale.format(message, &arguments).unwrap(), expected);
        assert_eq!(
            locale.format(message, &arguments[1..]),
            Err(FormatError { name: "shortcut" })
        );
    }
}

#[test]
fn resolves_primary_language_subtags() {
    for (name, expected) in [
        ("", Locale::En),
        ("C.UTF-8", Locale::En),
        ("ru-RU", Locale::En),
        ("pt_BR", Locale::PtBr),
        ("PT-PT", Locale::PtBr),
        ("pt_BR.UTF-8@variant", Locale::PtBr),
        ("eS-mX", Locale::Es),
        (" es_ES@traditional ", Locale::Es),
        ("EN_gb", Locale::En),
    ] {
        assert_eq!(Locale::detect(name), expected, "{name}");
    }
    assert_eq!(Locale::ALL.map(Locale::tag), ["en", "pt-BR", "es"]);
}
