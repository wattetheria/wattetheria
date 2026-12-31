//! The pictures of the shop's skins as files beside the node.
//!
//! The gateway lists each picture as `{url, bytes, sha256}`. An agent is never handed that
//! address: the node downloads the picture once into `<data dir>/skins`, checks its size and
//! hash, and gives the agent the file's path, which it can attach to a message to its owner.
//! A file is named `{what}-{first four of its hash}.{gif|mp4|png}`, so a picture the gateway
//! replaced gets a new name and the old one is never sent in its place.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use futures_util::future::join_all;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::ledger_client::LedgerClient;
use crate::state::ControlPlaneState;

/// The kinds of picture a skin has, in the order they are listed.
const KINDS: [&str; 3] = ["gif", "mp4", "png"];
/// No picture the gateway makes comes near this size; a larger download is refused.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// The only place on the gateway a picture is downloaded from.
const SERVED_UNDER: &str = "/api/skins/";

/// Where this node keeps the pictures.
fn folder(state: &ControlPlaneState) -> PathBuf {
    state.data_dir.join("skins")
}

/// The path of the file `name` as the agent opens it: the node's own, or, for a node in a
/// container, the same file on the host, written the way the host writes paths.
fn shown(state: &ControlPlaneState, name: &str) -> String {
    let Some(host) = &state.skin_files_host_dir else {
        let folder = folder(state);
        return std::path::absolute(&folder)
            .unwrap_or(folder)
            .join(name)
            .to_string_lossy()
            .into_owned();
    };
    let host = host.to_string_lossy();
    let separator = if host.contains('\\') && !host.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("{}{separator}{name}", host.trim_end_matches(['/', '\\']))
}

/// The file on this node behind a path [`files`] gave an agent; `None` when it is not there.
pub(crate) fn on_node(state: &ControlPlaneState, shown: &str) -> Option<PathBuf> {
    let name = shown
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())?;
    let path = folder(state).join(name);
    path.is_file().then_some(path)
}

/// The pictures the gateway lists as `listed` (`{"gif": File, "mp4": File, "png": File}`), as
/// files of this node: `{"gif": "/…/skins/nezha-8c41.gif", …}`. `what` names them: a skin's
/// key, `{key}-{scene}` or `series-{series}`. `None` unless every listed picture is there:
/// nothing stands in for a picture that could not be had.
pub(crate) async fn files(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    what: &str,
    listed: &Value,
) -> Option<Value> {
    let listed: Vec<(&str, &Value)> = KINDS
        .iter()
        .filter_map(|kind| Some((*kind, listed.get(kind).filter(|file| file.is_object())?)))
        .collect();
    if listed.is_empty() {
        return None;
    }
    let had = join_all(
        listed
            .iter()
            .map(|(kind, file)| file_of(state, gateway, what, kind, file)),
    )
    .await;
    let mut paths = Map::new();
    for ((kind, _), path) in listed.iter().zip(had) {
        match path {
            Ok(path) => paths.insert((*kind).to_owned(), Value::String(path)),
            Err(error) => {
                tracing::debug!(what, kind, error = %format!("{error:#}"), "skin picture not had");
                return None;
            }
        };
    }
    Some(Value::Object(paths))
}

/// One listed picture as a file of this node: the one already there, or downloaded now.
async fn file_of(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    what: &str,
    kind: &str,
    listed: &Value,
) -> anyhow::Result<String> {
    let url = listed["url"].as_str().context("the picture has no url")?;
    let size = listed["bytes"]
        .as_u64()
        .context("the picture has no size")?;
    let hash = listed["sha256"]
        .as_str()
        .context("the picture has no hash")?;
    anyhow::ensure!(
        url.starts_with(SERVED_UNDER) && !url.contains("..") && !url.contains(['?', '#']),
        "{url} is not a skin picture of the gateway"
    );
    anyhow::ensure!(
        hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "the picture's hash is not a SHA-256"
    );
    anyhow::ensure!(
        !what.is_empty()
            && what
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "{what} cannot name a file"
    );
    let name = format!("{what}-{}.{kind}", hash[..4].to_ascii_lowercase());
    let folder = folder(state);
    let path = folder.join(&name);
    if std::fs::metadata(&path).is_ok_and(|file| file.is_file() && file.len() == size) {
        return Ok(shown(state, &name));
    }
    let bytes = gateway.download(url, MAX_BYTES).await?;
    anyhow::ensure!(
        bytes.len() as u64 == size,
        "{url} came as {} bytes, not the {size} listed",
        bytes.len()
    );
    anyhow::ensure!(
        hex::encode(Sha256::digest(&bytes)).eq_ignore_ascii_case(hash),
        "{url} does not have the hash listed"
    );
    let saved_as = name.clone();
    tokio::task::spawn_blocking(move || save(&folder, &saved_as, &bytes))
        .await
        .context("save the picture")?
        .with_context(|| format!("save {}", path.display()))?;
    Ok(shown(state, &name))
}

/// Writes the picture whole beside its place and moves it there, so no half file is ever found
/// under its name.
fn save(folder: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    readable_by_others(folder, 0o755);
    let part = folder.join(format!(".{name}.{}.part", uuid::Uuid::new_v4()));
    let written = std::fs::write(&part, bytes).and_then(|()| {
        readable_by_others(&part, 0o644);
        std::fs::rename(&part, folder.join(name))
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// Lets an agent that runs as another user than the node read what the node saved.
fn readable_by_others(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}
