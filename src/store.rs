//! Project storage: one folder per project holding project.json, thumb.png and copies of its media.
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub fn root() -> PathBuf {
    if let Some(p) = std::env::var_os("TWEENLINE_DATA") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("Tweenline").join("projects")
}

/// Ids and file names are checked so a request can never leave the projects folder.
fn folder(root: &Path, id: &str) -> Result<PathBuf, String> {
    let ok = !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if ok { Ok(root.join(id)) } else { Err("bad project id".into()) }
}

pub fn file(root: &Path, id: &str, name: &str) -> Result<PathBuf, String> {
    let asset = name
        .strip_prefix("asset")
        .is_some_and(|n| !n.is_empty() && n.len() <= 30 && n.bytes().all(|b| b.is_ascii_digit()));
    if !(asset || name == "project.json" || name == "thumb.png" || name == "settings.json") {
        return Err("bad file name".into());
    }
    Ok(folder(root, id)?.join(name))
}

/// Writes to a temporary file first, so a crash cannot leave a half-written project.
pub fn write(path: &Path, body: &mut impl std::io::Read, expected: u64) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(path.parent().ok_or("bad path")?).map_err(text)?;
    let tmp = path.with_extension("tmp");
    let copied = {
        let mut f = std::fs::File::create(&tmp).map_err(text)?;
        std::io::copy(body, &mut f).map_err(text)?
    };
    if copied != expected {
        let _ = std::fs::remove_file(&tmp);
        return Err("upload was cut off".into());
    }
    std::fs::rename(&tmp, path).map_err(text)
}

/// One line per project: id, last save time in seconds and size in bytes, separated by tabs.
pub fn list(root: &Path) -> String {
    let mut found: Vec<(u64, String, u64)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let saved = e.path().join("project.json").metadata().ok()?.modified().ok()?;
            let secs = saved.duration_since(UNIX_EPOCH).ok()?.as_secs();
            let bytes = std::fs::read_dir(e.path()).ok()?.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
            Some((secs, e.file_name().into_string().ok()?, bytes))
        })
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found.iter().map(|(t, id, n)| format!("{id}\t{t}\t{n}\n")).collect()
}

pub fn delete(root: &Path, id: &str) -> Result<(), String> {
    std::fs::remove_dir_all(folder(root, id)?).map_err(|e| e.to_string())
}

pub fn duplicate(root: &Path, id: &str, to: &str) -> Result<(), String> {
    let (from, to) = (folder(root, id)?, folder(root, to)?);
    let text = |e: std::io::Error| e.to_string();
    std::fs::create_dir(&to).map_err(text)?;
    for entry in std::fs::read_dir(from).map_err(text)?.flatten() {
        std::fs::copy(entry.path(), to.join(entry.file_name())).map_err(text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_escape_the_projects_folder() {
        let r = Path::new("root");
        assert!(file(r, "p1", "project.json").is_ok() && file(r, "p1", "asset42").is_ok());
        for (id, name) in [("..", "project.json"), ("a/b", "thumb.png"), ("p1", "../x"), ("p1", "asset"), ("", "thumb.png")] {
            assert!(file(r, id, name).is_err(), "{id} {name}");
        }
    }
}
