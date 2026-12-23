//! Hub project slug resolution.
//!
//! Order: the positional argument, `$TIDETABLE_PROJECT`, a `slug` key in the
//! nearest `.tidetable/config.json`, then the picker. Never reads
//! git remotes: the suite is not tied to one host.

use std::path::Path;

/// Environment variable that names the project when the argument is absent.
pub const ENV: &str = "TIDETABLE_PROJECT";

/// First non-empty of argument, environment, config — in that order.
pub fn resolve(
    arg: Option<String>,
    env_project: Option<String>,
    config: Option<String>,
) -> Option<String> {
    [arg, env_project, config]
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
}

/// The hub to use, or `None` for a local todo file.
///
/// `--local` and `--server` are explicit. A server only inherited from the environment yields
/// to an argument that is an existing file, the rule of `server_url` in
/// `tidetable/remote.py`. A file, not any path: a slug can also name a directory.
pub fn server(
    local: bool,
    flag: Option<String>,
    env_server: Option<String>,
    arg: Option<&str>,
) -> Option<String> {
    if local {
        return None;
    }
    if flag.as_deref().is_some_and(|f| !f.trim().is_empty()) {
        return flag;
    }
    env_server.filter(|_| !arg.is_some_and(|a| Path::new(a).is_file()))
}

/// The `slug` key of the nearest `.tidetable/config.json`, walking up from `start`.
///
/// A config without a slug does not stop the walk: the repo root may be above a
/// subdirectory that has its own unrelated `.tidetable` directory.
pub fn config_slug(start: &Path) -> Option<String> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let path = d.join(".tidetable").join("config.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(slug) = value.get("slug").and_then(serde_json::Value::as_str) {
                    let slug = slug.trim();
                    if !slug.is_empty() {
                        return Some(slug.to_string());
                    }
                }
            }
        }
        dir = d.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_beats_env_beats_config() {
        let arg = Some("arg".to_string());
        let env = Some("env".to_string());
        let cfg = Some("cfg".to_string());
        assert_eq!(resolve(arg.clone(), env.clone(), cfg.clone()), arg);
        assert_eq!(resolve(None, env.clone(), cfg.clone()), env);
        assert_eq!(resolve(None, None, cfg.clone()), cfg);
        assert_eq!(resolve(None, None, None), None);
    }

    #[test]
    fn an_inherited_server_yields_to_an_existing_file_only() {
        let root = std::env::temp_dir().join(format!("tt-server-{}", std::process::id()));
        std::fs::create_dir_all(root.join("demo")).unwrap();
        let file = root.join("todo.json");
        std::fs::write(&file, "{}").unwrap();
        let (file, dir) = (file.to_str().unwrap(), root.join("demo"));
        let env = || Some("http://env".to_string());
        let flag = || Some("http://flag".to_string());

        assert_eq!(server(false, None, env(), Some(file)), None);
        assert_eq!(server(false, None, env(), Some("demo")), env());
        // A slug may share its name with a directory.
        assert_eq!(server(false, None, env(), dir.to_str()), env());
        assert_eq!(server(false, None, env(), None), env());
        assert_eq!(server(false, flag(), env(), Some(file)), flag());
        assert_eq!(server(false, Some(" ".into()), env(), Some(file)), None);
        assert_eq!(server(true, flag(), env(), None), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn blank_values_do_not_win() {
        assert_eq!(
            resolve(Some("  ".into()), Some("".into()), Some("cfg".into())),
            Some("cfg".to_string())
        );
    }

    #[test]
    fn config_slug_walks_up_and_ignores_a_config_without_one() {
        let root = std::env::temp_dir().join(format!("tt-slug-{}", std::process::id()));
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(nested.join(".tidetable")).unwrap();
        std::fs::write(
            nested.join(".tidetable").join("config.json"),
            r#"{"other": 1}"#,
        )
        .unwrap();
        assert_eq!(config_slug(&nested), None);
        std::fs::create_dir_all(root.join(".tidetable")).unwrap();
        std::fs::write(
            root.join(".tidetable").join("config.json"),
            r#"{"slug": " demo "}"#,
        )
        .unwrap();
        assert_eq!(config_slug(&nested), Some("demo".to_string()));
        std::fs::remove_dir_all(&root).ok();
    }
}
