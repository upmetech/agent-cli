use super::*;
use std::io::Write;

pub(super) fn write(root: &Path, response: &Value) -> Result<PathBuf> {
    let key = hash(response["start"].as_str().context("unknown_id")?);
    let path = inputs::safe(root, Path::new(&format!(".agent/graph/screen-{key}.html")))?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("invalid_path")?)?;
    // Only the selected graph and its evidence belong in the portable file.
    let data = [
        "start",
        "nodes",
        "edges",
        "evidence",
        "snapshotId",
        "completeness",
        "truncated",
        "diagnostics",
        "uses",
        "projectCompleteness",
        "selectionCompleteness",
        "nextCursor",
        "continueAt",
    ]
    .into_iter()
    .map(|k| (k, &response[k]))
    .collect::<Map<_, _>>();
    // Prevent even a literal closing script tag in untrusted source data.
    let payload = serde_json::to_string(&data)?.replace('<', "\\u003c");
    let page = include_str!("screen.html").replacen("GRAPH_PAYLOAD", &payload, 1);
    tmp.write_all(page.as_bytes())?;
    tmp.persist(&path)?;
    Ok(path)
}
