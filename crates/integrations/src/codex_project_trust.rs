//! Exact-directory Codex folder trust in generated saved-configuration homes (ADR0367).
//!
//! Only `projects[<directory>].trust_level` is read or written; other content of a Codex
//! `config.toml` (including secrets) is never copied between homes.
use toml_edit::{DocumentMut, Item, Table, value};

const TRUSTED: &str = "trusted";

/// The decision a previously generated home records for one exact directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexProjectTrust {
    /// Native Codex stored `trust_level = "trusted"` for this exact directory.
    Trusted,
    /// An explicit non-trusted, malformed or unreadable record. Never look past it.
    Denied,
    /// The directory is not recorded here; older homes may still be consulted.
    Absent,
}

/// Classifies one native `config.toml` for the exact directory key.
#[must_use]
pub fn codex_project_trust(config: &str, directory: &str) -> CodexProjectTrust {
    let Ok(document) = config.parse::<DocumentMut>() else {
        return CodexProjectTrust::Denied;
    };
    let Some(projects) = document.get("projects") else {
        return CodexProjectTrust::Absent;
    };
    let Some(projects) = projects.as_table_like() else {
        return CodexProjectTrust::Denied;
    };
    match projects.get(directory) {
        None => CodexProjectTrust::Absent,
        Some(entry) => match entry
            .as_table_like()
            .and_then(|entry| entry.get("trust_level"))
            .and_then(Item::as_str)
        {
            Some(TRUSTED) => CodexProjectTrust::Trusted,
            _ => CodexProjectTrust::Denied,
        },
    }
}

/// Adds only `projects[<directory>].trust_level = "trusted"` to a saved configuration.
/// Returns `None` (keep the original bytes) when the configuration cannot be edited safely or
/// already sets an explicit trust level for this directory.
#[must_use]
pub fn with_codex_project_trust(config: &str, directory: &str) -> Option<String> {
    if directory.is_empty() || directory.chars().any(char::is_control) {
        return None;
    }
    let mut document = config.parse::<DocumentMut>().ok()?;
    let root = document.as_table_mut();
    if !root.contains_key("projects") {
        let mut projects = Table::new();
        projects.set_implicit(true);
        root.insert("projects", Item::Table(projects));
    }
    let projects = root.get_mut("projects")?.as_table_like_mut()?;
    match projects.get(directory) {
        Some(entry) if entry.as_table_like()?.contains_key("trust_level") => return None,
        Some(_) => {}
        None => {
            projects.insert(directory, Item::Table(Table::new()));
        }
    }
    projects
        .get_mut(directory)?
        .as_table_like_mut()?
        .insert("trust_level", value(TRUSTED));
    let edited = document.to_string();
    (codex_project_trust(&edited, directory) == CodexProjectTrust::Trusted).then_some(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "/work/project";

    #[test]
    fn classifies_only_the_exact_directory() {
        let config = r#"
model = "m"
[projects."/work/project"]
trust_level = "trusted"
[projects."/work"]
trust_level = "untrusted"
"#;
        assert_eq!(codex_project_trust(config, DIR), CodexProjectTrust::Trusted);
        assert_eq!(
            codex_project_trust(config, "/work"),
            CodexProjectTrust::Denied
        );
        assert_eq!(
            codex_project_trust(config, "/work/project/sub"),
            CodexProjectTrust::Absent
        );
        assert_eq!(
            codex_project_trust("model = 1", DIR),
            CodexProjectTrust::Absent
        );
        assert_eq!(
            codex_project_trust(
                "projects = { \"/work/project\" = { trust_level = \"trusted\" } }",
                DIR
            ),
            CodexProjectTrust::Trusted
        );
    }

    #[test]
    fn malformed_or_incomplete_records_deny() {
        for config in [
            "not = [valid",
            "projects = 1",
            "[projects.\"/work/project\"]\nother = true",
            "[projects.\"/work/project\"]\ntrust_level = true",
            "projects.\"/work/project\" = \"trusted\"",
        ] {
            assert_eq!(
                codex_project_trust(config, DIR),
                CodexProjectTrust::Denied,
                "{config}"
            );
        }
    }

    #[test]
    fn adds_only_the_trust_key_and_keeps_original_content() {
        let config = "# keep\nmodel = \"m\"\nmodel_provider = \"p\"\n\n[model_providers.p]\nbase_url = \"http://127.0.0.1:1\"\n";
        let edited = with_codex_project_trust(config, DIR).unwrap();
        assert!(edited.starts_with(config), "{edited}");
        let document = edited.parse::<DocumentMut>().unwrap();
        let projects = document["projects"].as_table().unwrap();
        assert_eq!(projects.len(), 1);
        let entry = projects[DIR].as_table().unwrap();
        assert_eq!(entry.len(), 1);
        assert_eq!(entry["trust_level"].as_str(), Some("trusted"));
    }

    #[test]
    fn merges_existing_projects_without_overriding_explicit_levels() {
        let other = "[projects.\"/other\"]\ntrust_level = \"trusted\"\n";
        let edited = with_codex_project_trust(other, DIR).unwrap();
        assert_eq!(
            codex_project_trust(&edited, "/other"),
            CodexProjectTrust::Trusted
        );
        assert_eq!(
            codex_project_trust(&edited, DIR),
            CodexProjectTrust::Trusted
        );
        let inline = "projects = { \"/other\" = { trust_level = \"trusted\" } }\n";
        let edited = with_codex_project_trust(inline, DIR).unwrap();
        assert_eq!(
            codex_project_trust(&edited, DIR),
            CodexProjectTrust::Trusted
        );
        let partial = "[projects.\"/work/project\"]\nnote = \"x\"\n";
        let edited = with_codex_project_trust(partial, DIR).unwrap();
        assert_eq!(
            codex_project_trust(&edited, DIR),
            CodexProjectTrust::Trusted
        );
        assert!(edited.contains("note = \"x\""));
        let explicit = "[projects.\"/work/project\"]\ntrust_level = \"untrusted\"\n";
        assert_eq!(with_codex_project_trust(explicit, DIR), None);
        assert_eq!(with_codex_project_trust("projects = 1", DIR), None);
        assert_eq!(with_codex_project_trust("not = [valid", DIR), None);
        assert_eq!(with_codex_project_trust("", "/a\nb"), None);
    }

    #[test]
    fn quotes_unusual_directory_keys() {
        let directory = "/work/with \"quote\" and ]bracket.";
        let edited = with_codex_project_trust("", directory).unwrap();
        assert_eq!(
            codex_project_trust(&edited, directory),
            CodexProjectTrust::Trusted
        );
        assert_eq!(
            codex_project_trust(&edited, "/work/with"),
            CodexProjectTrust::Absent
        );
    }
}
