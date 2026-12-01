use super::*;
use std::fs;
use std::io::{ErrorKind, Write};

type SettingsFile = serde_json::Map<String, serde_json::Value>;

// Keep the read-modify-write under one lock across console handlers.
static SETTINGS_WRITE: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize, Debug)]
pub(super) struct Settings {
    pub(super) default_cwd: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SettingsPatch {
    default_cwd: String,
}

fn path() -> PathBuf {
    crate::skills::personal_dir().join("settings.json")
}

/// Read the file's raw fields: a missing file is an empty map (first boot),
/// anything else — unreadable or unparseable — is an error the callers turn
/// into a warning (load) or a from-scratch rebuild (save).
fn read(path: &Path) -> anyhow::Result<SettingsFile> {
    let body = match fs::read(path) {
        Ok(body) => body,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(SettingsFile::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    serde_json::from_slice(&body).with_context(|| format!("parsing {}", path.display()))
}

fn settings_error(e: anyhow::Error) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

/// The settings the console serves. The personal store is machine-written
/// and atomic, so anything unreadable/unparseable/invalid in it is external
/// damage — and it degrades to "no setting" with a server-side warning,
/// exactly like a corrupt manifest or a malformed `harnesses.yml` (the
/// console keeps working, the picker asks again, the next PATCH rewrites
/// the file). GET therefore ALWAYS answers one of its two documented
/// shapes instead of bricking the console on a bad personal file.
pub(super) fn load() -> Settings {
    load_from(&path())
}

fn load_from(path: &Path) -> Settings {
    unset_with_warning(
        path,
        read(path).and_then(|file| {
            serde_json::from_value(serde_json::Value::Object(file))
                .with_context(|| format!("reading default_cwd in {}", path.display()))
                .and_then(|s: Settings| {
                    if s.default_cwd
                        .as_deref()
                        .is_some_and(|dir| !Path::new(dir).is_absolute())
                    {
                        anyhow::bail!("default_cwd in {} is not an absolute path", path.display());
                    }
                    Ok(s)
                })
        }),
    )
}

/// Map any load failure to "unset" and say so on stderr — the warning is
/// the operator's trail, the picker is the repair path.
fn unset_with_warning(path: &Path, r: anyhow::Result<Settings>) -> Settings {
    match r {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "warning: {e:#} — treating the project folder as unset; \
                 saving a folder in the console rewrites {}",
                path.display()
            );
            Settings { default_cwd: None }
        }
    }
}

pub(super) async fn get() -> Result<Json<Settings>, ApiError> {
    Ok(Json(load()))
}

pub(super) async fn patch(Json(req): Json<SettingsPatch>) -> Result<Json<Settings>, ApiError> {
    patch_from(&path(), &req.default_cwd).map(Json)
}

/// The whole PATCH contract on an explicit file (test seam; the handler
/// only supplies the real path): resolve the typed folder to a normalized
/// absolute one, save it atomically, answer with it. A validation failure
/// (400) never touches the file; a failed save (500) leaves the previous
/// setting in place.
pub(super) fn patch_from(path: &Path, raw: &str) -> Result<Settings, ApiError> {
    let dir = chat::resolve_project_dir(raw.trim())
        .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
    let dir = dir.into_os_string().into_string().map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "project folder path is not valid UTF-8".into(),
        )
    })?;
    save(path, &dir).map_err(settings_error)?;
    Ok(Settings {
        default_cwd: Some(dir),
    })
}

fn save(path: &Path, dir: &str) -> anyhow::Result<()> {
    let _guard = state::lock_recovering(&SETTINGS_WRITE, "personal settings");
    // Read-modify-write so the file's other fields survive. A file that no
    // longer parses has nothing left to preserve (zori itself only writes
    // it atomically, so corruption is external): the operator's PATCH then
    // rebuilds the store instead of failing forever — the strict read used
    // to brick both this save and every future one until a manual edit.
    let mut file = read(path).unwrap_or_else(|e| {
        eprintln!("warning: {e:#} — rewriting {} from scratch", path.display());
        SettingsFile::new()
    });
    file.insert("default_cwd".into(), json!(dir));
    let body = serde_json::to_vec_pretty(&file)?;

    let parent = path
        .parent()
        .context("settings path has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let tmp = parent.join(format!(
        ".settings-{}-{}.tmp",
        std::process::id(),
        crate::artifacts::next_millis()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut pending = options
        .open(&tmp)
        .with_context(|| format!("opening {} for writing", tmp.display()))?;
    let result = pending.write_all(&body).and_then(|()| pending.sync_all());
    drop(pending);
    let result = result
        .with_context(|| format!("writing {}", tmp.display()))
        .and_then(|()| {
            fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
        });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id(tag));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn body(path: &Path) -> String {
        String::from_utf8(fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn saving_default_cwd_preserves_other_settings_and_rebuilds_a_corrupt_file() {
        let root = root("zori-settings-test");
        let path = root.join(".zori").join("settings.json");
        let cwd = root.to_str().unwrap();
        assert!(read(&path).unwrap().is_empty());
        save(&path, cwd).unwrap();
        let mut file = read(&path).unwrap();
        assert_eq!(file["default_cwd"], cwd);
        file.insert("other".into(), json!({ "keep": [true, 2] }));
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

        let selected = root.join("next");
        save(&path, selected.to_str().unwrap()).unwrap();
        file.insert("default_cwd".into(), json!(selected));
        assert_eq!(read(&path).unwrap(), file);

        // A corrupt file is rebuilt, not refused: the strict read used to
        // make every future save (and GET) fail until a manual edit.
        let malformed = b"{\"other\":";
        fs::write(&path, malformed).unwrap();
        save(&path, cwd).unwrap();
        assert_eq!(read(&path).unwrap()["default_cwd"], cwd);
        assert!(fs::read_to_string(&path).unwrap().starts_with('{'));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn get_returns_null_until_a_folder_is_saved_and_the_path_after_a_restart() {
        let root = root("zori-settings-get");
        let path = root.join("settings.json");
        // Missing file (first boot), a file with other fields only ("old"
        // config), and default_cwd: null all read as unset.
        assert_eq!(load_from(&path).default_cwd, None);
        fs::write(&path, b"{\"other\": 1}").unwrap();
        assert_eq!(load_from(&path).default_cwd, None);
        fs::write(&path, b"{\"default_cwd\": null}").unwrap();
        assert_eq!(load_from(&path).default_cwd, None);
        // Save → re-read from disk as a fresh server process would.
        patch_from(&path, root.to_str().unwrap()).unwrap();
        assert_eq!(
            load_from(&path).default_cwd.as_deref(),
            Some(root.canonicalize().unwrap().to_str().unwrap())
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_or_invalid_settings_read_as_unset_without_touching_the_file() {
        let root = root("zori-settings-corrupt");
        let path = root.join("settings.json");
        for bad in [
            "{\"other\":",
            "[1, 2]",
            "\"x\"",
            "{\"default_cwd\": 5}",
            "{\"default_cwd\": \"rel/path\"}",
        ] {
            fs::write(&path, bad).unwrap();
            assert_eq!(load_from(&path).default_cwd, None, "{bad} reads as unset");
            assert_eq!(body(&path), bad, "GET never rewrites the file: {bad}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_validates_the_folder_and_returns_the_normalized_absolute_path() {
        let root = root("zori-settings-patch");
        let path = root.join(".zori").join("settings.json");
        let a = root.join("a");
        fs::create_dir_all(&a).unwrap();
        // A dot-and-slash-padded path comes back canonical; on unix a
        // symlinked alias proves the normalization resolves links too.
        #[cfg(unix)]
        let typed = {
            let link = root.join("to-a");
            std::os::unix::fs::symlink(&a, &link).unwrap();
            format!("{}/./to-a/../to-a/", root.display())
        };
        #[cfg(not(unix))]
        let typed = format!("{}/./a/../a/", root.display());
        let got = patch_from(&path, &typed).unwrap();
        let want = a.canonicalize().unwrap().to_str().unwrap().to_string();
        assert_eq!(got.default_cwd.as_deref(), Some(want.as_str()));
        // …and the same normalized value is what a restart reads back.
        assert_eq!(load_from(&path).default_cwd.as_deref(), Some(want.as_str()));

        // Empty, a file, a missing path and an unenterable directory are all
        // 400 with a reason, and none of them touches the saved setting.
        let before = body(&path);
        for (raw, why) in [
            ("   ", "empty"),
            (root.join("f.txt").to_str().unwrap(), "not a directory"),
            (root.join("nope").to_str().unwrap(), "unavailable"),
        ] {
            fs::write(root.join("f.txt"), b"x").unwrap();
            let e = patch_from(&path, raw).unwrap_err();
            assert_eq!(e.0, StatusCode::BAD_REQUEST, "{why}: {e:?}");
            assert!(e.1.contains(why), "{why} names the cause: {e:?}");
            assert_eq!(body(&path), before, "a 400 preserves the saved setting");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = root.join("locked");
            fs::create_dir_all(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
            let e = patch_from(&path, locked.to_str().unwrap()).unwrap_err();
            assert_eq!(e.0, StatusCode::BAD_REQUEST, "no x-bit → 400: {e:?}");
            assert!(e.1.contains("unavailable"), "names the cause: {e:?}");
            assert_eq!(body(&path), before, "a 400 preserves the saved setting");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_save_is_500_and_keeps_the_previous_setting() {
        use std::os::unix::fs::PermissionsExt;
        let root = root("zori-settings-readonly");
        let store = root.join(".zori");
        fs::create_dir_all(&store).unwrap();
        let path = store.join("settings.json");
        let a = root.join("a");
        fs::create_dir_all(&a).unwrap();
        patch_from(&path, a.to_str().unwrap()).expect("writable at first");
        let before = body(&path);
        // A read-only store cannot take the temp file: 500, file untouched.
        fs::set_permissions(&store, fs::Permissions::from_mode(0o500)).unwrap();
        let e = patch_from(&path, root.to_str().unwrap()).unwrap_err();
        assert_eq!(e.0, StatusCode::INTERNAL_SERVER_ERROR, "{e:?}");
        assert_eq!(body(&path), before, "a failed save preserves the setting");
        // No stray temp files were left behind either.
        let leftovers: Vec<_> = fs::read_dir(&store)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".settings-"))
            .collect();
        assert!(leftovers.is_empty(), "no temp files: {leftovers:?}");
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
