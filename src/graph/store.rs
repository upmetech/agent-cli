use super::{
    inputs::{Inputs, capture, safe},
    *,
};
use rusqlite::{Connection, OptionalExtension, params};
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Packet {
    schema_version: u8,
    repo: String,
    revision: String,
    input_digest: String,
    analyzer_version: u32,
    #[serde(flatten)]
    facts: Graph,
}
pub fn execute(root: &Path, a: &GraphArgs, i: &Inputs) -> Result<Option<(Value, u8)>> {
    let file = safe(root, Path::new(".agent/graph/graph.db"))?;
    for ext in ["db-wal", "db-shm", "db-journal"] {
        ensure!(!file.with_extension(ext).is_symlink(), "invalid_path")
    }
    let status = matches!(a.command, Cmd::Status);
    let verify = matches!(a.command, Cmd::Verify);
    ensure!(status || a.snapshot.is_none(), "invalid_snapshot");
    if !file.exists() && (status || verify) {
        ensure!(!verify, "baseline_missing");
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","freshness":"missing"}),
            1,
        )));
    }
    if !file.exists() {
        let dir = file.parent().unwrap();
        fs::create_dir_all(dir)?;
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        {
            let init = Connection::open(tmp.path())?;
            init.execute_batch(include_str!("schema.sql"))?;
            init.execute_batch("PRAGMA application_id=0x41473531; PRAGMA user_version=1;")?;
        }
        if let Err(e) = tmp.persist_noclobber(&file) {
            ensure!(
                e.error.kind() == std::io::ErrorKind::AlreadyExists,
                "invalid_snapshot"
            );
        }
    }
    let mut db = if status || verify {
        Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
    } else {
        fs::create_dir_all(file.parent().unwrap())?;
        Connection::open(file)?
    };
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    {
        let identity: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(identity == 0x41473531 && version == 1, "invalid_snapshot");
        let blank = Connection::open_in_memory()?;
        blank.execute_batch(include_str!("schema.sql"))?;
        let schema = "SELECT group_concat(sql, char(10)) FROM (SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name)";
        ensure!(
            db.query_row(schema, [], |r| r.get::<_, Option<String>>(0))?
                == blank.query_row(schema, [], |r| r.get::<_, Option<String>>(0))?,
            "invalid_snapshot"
        );
    }
    if verify {
        let mut copy = Connection::open_in_memory()?;
        rusqlite::backup::Backup::new(&db, &mut copy)?.run_to_completion(
            128,
            std::time::Duration::from_millis(5),
            None,
        )?;
        db = copy;
    }
    let tx = db.transaction()?;
    let baseline = tx
        .query_row("SELECT snapshot FROM views WHERE view=?", [&i.view], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    if status {
        ensure!(
            a.snapshot
                .as_ref()
                .is_none_or(|s| Some(s) == baseline.as_ref()),
            "invalid_snapshot"
        );
        let fresh = baseline.as_ref() == Some(&i.snapshot);
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","snapshotId":baseline,"inputs":i.meta,"freshness":if fresh{"fresh"}else if baseline.is_none(){"missing"}else{"stale"}}),
            u8::from(!fresh),
        )));
    }
    ensure!(!verify || baseline.is_some(), "baseline_missing");
    let mut packets = vec![];
    let mut graph = Graph::default();
    let mut full = Graph::default();
    let mut clean_packets = vec![];
    for (repo, meta) in &i.meta {
        let key = hash(format!("{repo}{meta}"));
        let cached = tx
            .query_row("SELECT body FROM packets WHERE digest=?", [&key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        let create = || Packet {
            schema_version: 1,
            repo: repo.clone(),
            revision: meta["head"].as_str().unwrap().to_string(),
            input_digest: key.clone(),
            analyzer_version: inputs::ANALYZER_VERSION,
            facts: extract::repo(i, repo),
        };
        let part = if let Some(raw) = cached {
            let packet: Packet = serde_json::from_str(&raw)?;
            ensure!(
                packet.schema_version == 1
                    && packet.repo == *repo
                    && packet.input_digest == key
                    && packet.revision == meta["head"]
                    && packet.analyzer_version == inputs::ANALYZER_VERSION,
                "invalid_snapshot"
            );
            packet
        } else {
            create()
        };
        if verify {
            let fresh = create();
            clean_packets.push((key.clone(), serde_json::to_string(&fresh)?));
            full.merge(fresh.facts);
        }
        packets.push((key, serde_json::to_string(&part)?));
        graph.merge(part.facts);
    }
    tx.commit()?;
    extract::link(i, &mut graph);
    graph.diagnostics.dedup();
    let mut diff = false;
    if verify {
        extract::link(i, &mut full);
        full.diagnostics.dedup();
        diff = graph != full;
    }
    if capture(root, a)?.snapshot != i.snapshot {
        return Ok(None);
    }
    if !publish(&mut db, i, baseline, packets, &graph)? {
        return Ok(None);
    }
    if verify {
        let mut clean = Connection::open_in_memory()?;
        clean.execute_batch(include_str!("schema.sql"))?;
        publish(&mut clean, i, None, clean_packets, &full)?;
        diff |= persisted(&clean, i)? != persisted(&db, i)?;
    }
    if diff {
        graph.issue("verification_mismatch", "incremental")
    }
    Ok(Some(query::response(a, i, graph)?))
}

fn persisted(db: &Connection, i: &Inputs) -> Result<Vec<String>> {
    let mut stmt=db.prepare("SELECT json_array(src,kind,dst,body) AS data FROM edges WHERE view=?1 UNION ALL SELECT json_array(digest,body) FROM packets JOIN links USING(digest) WHERE view=?1 ORDER BY data")?;
    Ok(stmt
        .query_map([&i.view], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
fn publish(
    db: &mut Connection,
    i: &Inputs,
    baseline: Option<String>,
    packets: Vec<(String, String)>,
    graph: &Graph,
) -> Result<bool> {
    if baseline.as_ref() != Some(&i.snapshot) {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| anyhow::anyhow!("busy"))?;
        let previous = tx
            .query_row("SELECT snapshot FROM views WHERE view=?", [&i.view], |r| {
                r.get::<_, String>(0)
            })
            .optional()?;
        if previous != baseline {
            return Ok(false);
        }
        tx.execute(
            "INSERT OR REPLACE INTO views VALUES (?,?)",
            params![i.view, i.snapshot],
        )?;
        tx.execute("DELETE FROM links WHERE view=?", [&i.view])?;
        for (key, body) in packets {
            tx.execute(
                "INSERT OR IGNORE INTO packets VALUES (?,?)",
                params![key, body],
            )?;
            tx.execute("INSERT INTO links VALUES (?,?)", params![i.view, key])?;
        }
        tx.execute(
            "DELETE FROM packets WHERE digest NOT IN (SELECT digest FROM links)",
            [],
        )?;
        tx.execute("DELETE FROM edges WHERE view=?", [&i.view])?;
        for e in graph.edges.values() {
            tx.execute(
                "INSERT INTO edges VALUES (?,?,?,?,?)",
                params![
                    i.view,
                    e["from"].as_str(),
                    e["type"].as_str(),
                    e["to"].as_str(),
                    e.to_string()
                ],
            )?;
        }
        tx.commit()?;
    }
    Ok(true)
}
