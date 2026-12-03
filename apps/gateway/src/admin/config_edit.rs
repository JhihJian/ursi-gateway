//! Targeted edits of the config file, its text read, one table changed and
//! the text written back as it was, comments and all.

/// Sets provider `name`'s `enabled` in TOML `text`, as `[providers.NAME]`'s
/// `enabled`, and answers the text with it; every other byte stays as it
/// is. Switched on again, the key is removed rather than written `true`,
/// as on is the default. `Err` names the provider missing.
pub fn enabled(text: &str, provider: &str, on: bool) -> Result<String, String> {
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| e.message().to_owned())?;
    let Some(providers) = doc.get_mut("providers").and_then(|p| p.as_table_mut()) else {
        return Err(format!("no [providers] table for '{provider}' to sit in"));
    };
    let Some(provider_table) = providers.get_mut(provider).and_then(|p| p.as_table_mut()) else {
        return Err(format!("no [providers.{provider}] table"));
    };
    match on {
        false => {
            provider_table.insert("enabled", toml_edit::value(false));
        }
        true => {
            provider_table.remove("enabled");
        }
    }
    Ok(doc.to_string())
}

/// Sets provider `name`'s `models.include`/`exclude` in TOML `text`, as
/// `[providers.NAME.models]`, and answers the text with it; every other
/// byte stays as it is, comments included. A provider of no table yet gets
/// one, after the last of the text. `Err` names the provider missing.
///
/// An empty `include` is written as an empty array: all of the vendor's
/// models, and the ones it lists later too.
pub fn models(
    text: &str,
    provider: &str,
    include: &[String],
    exclude: &[String],
) -> Result<String, String> {
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| e.message().to_owned())?;
    let Some(providers) = doc.get_mut("providers").and_then(|p| p.as_table_mut()) else {
        return Err(format!("no [providers] table for '{provider}' to sit in"));
    };
    let Some(provider_table) = providers.get_mut(provider).and_then(|p| p.as_table_mut()) else {
        return Err(format!("no [providers.{provider}] table"));
    };
    let models = provider_table
        .entry("models")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let models = models
        .as_table_mut()
        .ok_or_else(|| format!("[providers.{provider}].models is not a table"))?;
    // Decor: a table own line, its arrays after their keys.
    models.set_implicit(false);
    let array = |values: &[String]| {
        let mut array = toml_edit::Array::new();
        for value in values {
            array.push(value.as_str());
        }
        toml_edit::value(array)
    };
    models.insert("include", array(include));
    models.insert("exclude", array(exclude));
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models_of(text: &str, provider: &str) -> (Vec<String>, Vec<String>) {
        let doc = text.parse::<toml_edit::DocumentMut>().expect("a document");
        let read = |key: &str| {
            doc["providers"][provider]["models"][key]
                .as_array()
                .expect(key)
                .iter()
                .map(|v| v.as_str().expect("a string").to_owned())
                .collect::<Vec<_>>()
        };
        (read("include"), read("exclude"))
    }

    #[test]
    fn a_first_table_is_written_after_the_provider_s_other_keys() {
        let text =
            "[providers.openai]\nvendor = \"openai\" # a comment\nkey = \"env:OPENAI_API_KEY\"\n";
        let edited = models(text, "openai", &["gpt-*".into()], &[]).expect("edited");
        assert_eq!(
            edited,
            "[providers.openai]\nvendor = \"openai\" # a comment\nkey = \"env:OPENAI_API_KEY\"\n\n[providers.openai.models]\ninclude = [\"gpt-*\"]\nexclude = []\n"
        );
        assert_eq!(
            models_of(&edited, "openai"),
            (vec!["gpt-*".to_owned()], vec![])
        );
    }

    #[test]
    fn an_existing_table_is_updated_in_place_keeping_the_rest() {
        let text = r#"[providers.openai]
vendor = "openai"
[providers.openai.models]
include = ["gpt-4*"]
exclude = []
# kept
[providers.other]
vendor = "groq"
"#;
        let edited = models(text, "openai", &[], &["*-realtime*".to_owned()]).expect("edited");
        assert!(edited.contains("# kept"), "{edited}");
        assert!(edited.contains("[providers.other]"), "{edited}");
        assert_eq!(
            models_of(&edited, "openai"),
            (vec![], vec!["*-realtime*".to_owned()])
        );
        assert!(
            !edited.contains("[providers.other.models]"),
            "the other provider is untouched"
        );
    }

    #[test]
    fn a_name_of_a_dash_is_found_without_quoting_errors() {
        let text = "[providers.azure-east]\nvendor = \"azure\"\n";
        let edited = models(text, "azure-east", &["gpt-*".into()], &[]).expect("edited");
        assert_eq!(
            models_of(&edited, "azure-east"),
            (vec!["gpt-*".to_owned()], vec![])
        );
    }

    #[test]
    fn switching_off_writes_enabled_false_and_on_removes_it() {
        let text =
            "[providers.openai]\nvendor = \"openai\" # a comment\nkey = \"env:OPENAI_API_KEY\"\n";
        let off = enabled(text, "openai", false).expect("edited");
        assert_eq!(
            off,
            "[providers.openai]\nvendor = \"openai\" # a comment\nkey = \"env:OPENAI_API_KEY\"\nenabled = false\n"
        );
        let on = enabled(&off, "openai", true).expect("edited");
        assert_eq!(on, text, "on again is the file as it was");
    }

    #[test]
    fn a_provider_of_no_table_is_an_error_that_names_it() {
        let text = "[providers.openai]\nvendor = \"openai\"\n";
        assert_eq!(
            enabled(text, "groq", false),
            Err("no [providers.groq] table".to_owned())
        );
        assert_eq!(
            enabled("listen = 8080\n", "openai", false),
            Err("no [providers] table for 'openai' to sit in".to_owned())
        );
    }

    #[test]
    fn models_of_a_provider_of_no_table_is_an_error_that_names_it() {
        let text = "[providers.openai]\nvendor = \"openai\"\n";
        assert_eq!(
            models(text, "groq", &[], &[]),
            Err("no [providers.groq] table".to_owned())
        );
        assert_eq!(
            models("listen = 8080\n", "openai", &[], &[]),
            Err("no [providers] table for 'openai' to sit in".to_owned())
        );
    }

    #[test]
    fn models_of_another_shape_is_an_error() {
        let text = "[providers.openai]\nmodels = 3\n";
        assert_eq!(
            models(text, "openai", &[], &[]),
            Err("[providers.openai].models is not a table".to_owned())
        );
    }
}
