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
    #[serde(default, rename = "fileFacts")]
    files: cache::Files,
    #[serde(flatten)]
    facts: Graph,
}
pub fn execute(root: &Path, a: &GraphArgs, i: &Inputs) -> Result<Option<(Value, u8)>> {
    let auto = i.profile.discovery.is_some();
    let (path, schema_sql, version_id) = if auto {
        (".agent/graph/graph-auto.db", include_str!("schema.sql"), 2)
    } else {
        (".agent/graph/graph.db", include_str!("legacy.sql"), 1)
    };
    let file = safe(root, Path::new(path))?;
    for ext in ["db-wal", "db-shm", "db-journal"] {
        ensure!(!file.with_extension(ext).is_symlink(), "invalid_path")
    }
    let status = matches!(a.command, Cmd::Status);
    let verify = matches!(a.command, Cmd::Verify);
    ensure!(status || a.snapshot.is_none(), "invalid_snapshot");
    if !file.exists() && (status || verify) {
        ensure!(!verify, "baseline_missing");
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","projectCompleteness":"partial","freshness":"missing"}),
            1,
        )));
    }
    if !file.exists() {
        let dir = file.parent().unwrap();
        fs::create_dir_all(dir)?;
        let tmp = tempfile::NamedTempFile::new_in(dir)?;
        {
            let init = Connection::open(tmp.path())?;
            init.execute_batch(schema_sql)?;
            init.execute_batch(&format!(
                "PRAGMA application_id=0x41473531; PRAGMA user_version={version_id};"
            ))?;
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
        ensure!(
            identity == 0x41473531 && version == version_id,
            "invalid_snapshot"
        );
        let blank = Connection::open_in_memory()?;
        blank.execute_batch(schema_sql)?;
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
        let mut current = Graph::default();
        if fresh {
            let mut stmt=tx.prepare("SELECT body FROM packets JOIN links USING(digest) WHERE view=? ORDER BY json_extract(body,'$.repo')")?;
            for row in stmt.query_map([&i.view], |r| r.get::<_, String>(0))? {
                current.merge(serde_json::from_str::<Packet>(&row?)?.facts)
            }
            extract::link(i, &mut current);
        }
        let has_gaps = !current.diagnostics.is_empty();
        return Ok(Some((
            json!({"schemaVersion":"graph.v1","snapshotId":baseline,"projectCompleteness":if fresh && !has_gaps{"complete"}else{"partial"},"inputs":i.meta,"freshness":if fresh{"fresh"}else if baseline.is_none(){"missing"}else{"stale"}}),
            u8::from(!fresh),
        )));
    }
    ensure!(!verify || baseline.is_some(), "baseline_missing");
    let mut packets = vec![];
    let mut graph = Graph::default();
    let mut full = Graph::default();
    let mut clean_packets = vec![];
    let mut counters = cache::Counters::default();
    let mut previous = Map::<String, (String, String)>::new();
    if auto {
        let mut stmt = tx.prepare("SELECT repo,scope,digest FROM file_index WHERE view=?")?;
        for row in stmt.query_map([&i.view], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
        })? {
            let (k, v) = row?;
            previous.insert(k, v);
        }
    }
    for (repo, meta) in &i.meta {
        let digests = serde_json::from_value::<Map<String, String>>(meta["files"].clone())?;
        counters.total += digests.len();
        let scope = hash(format!(
            "{}{}{}",
            meta["checkout"],
            meta["profile"],
            inputs::ANALYZER_VERSION
        ));
        let prior = previous.remove(repo);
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
            files: std::mem::take(&mut *i.cache.borrow_mut()),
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
            let mut reuse = None;
            if let Some((old_scope, digest)) = prior {
                let raw: String =
                    tx.query_row("SELECT body FROM packets WHERE digest=?", [digest], |r| {
                        r.get(0)
                    })?;
                let mut old: Packet = serde_json::from_str(&raw)?;
                ensure!(old.repo == *repo, "invalid_snapshot");
                counters.removed += old
                    .files
                    .digests
                    .keys()
                    .filter(|k| !digests.contains_key(*k))
                    .count();
                if old_scope == scope {
                    if old.files.digests == digests {
                        old.revision = meta["head"].as_str().unwrap().to_string();
                        old.input_digest = key.clone();
                        for e in old.facts.evidence.values_mut() {
                            let file = e["file"].as_str().unwrap().to_string();
                            e["revision"] = meta["head"].clone();
                            e["dirty"] = meta["dirty"][file].clone();
                        }
                        reuse = Some(old);
                    } else {
                        old.files
                            .facts
                            .retain(|file, _| digests.get(file) == old.files.digests.get(file));
                        *i.cache.borrow_mut() = old.files;
                    }
                }
            }
            if let Some(old) = reuse {
                old
            } else {
                counters.linked += 1;
                {
                    let mut f = i.cache.borrow_mut();
                    f.parsed = digests
                        .iter()
                        .filter(|(k, v)| f.digests.get(*k) != Some(*v))
                        .map(|(k, _)| k.clone())
                        .collect();
                    f.digests = digests.clone();
                }
                let new = create();
                counters.add(repo, &new.files);
                new
            }
        };
        if verify {
            *i.cache.borrow_mut() = cache::Files {
                digests,
                ..Default::default()
            };
            let fresh = create();
            clean_packets.push((key.clone(), serde_json::to_string(&fresh)?));
            full.merge(fresh.facts);
        }
        packets.push((key, serde_json::to_string(&part)?));
        graph.merge(part.facts);
    }
    for (_, digest) in previous.values() {
        let raw: String =
            tx.query_row("SELECT body FROM packets WHERE digest=?", [digest], |r| {
                r.get(0)
            })?;
        counters.removed += serde_json::from_str::<Packet>(&raw)?.files.digests.len();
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
        clean.execute_batch(schema_sql)?;
        publish(&mut clean, i, None, clean_packets, &full)?;
        diff |= persisted(&clean, i)? != persisted(&db, i)?;
    }
    if diff {
        graph.issue("verification_mismatch", "incremental")
    }
    let (mut result, code) = query::response(a, i, graph)?;
    result["coverage"]["counters"] = counters.value();
    Ok(Some((result, code)))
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
        if i.profile.discovery.is_some() {
            tx.execute("DELETE FROM file_index WHERE view=?", [&i.view])?;
            for (repo, meta) in &i.meta {
                let scope = hash(format!(
                    "{}{}{}",
                    meta["checkout"],
                    meta["profile"],
                    inputs::ANALYZER_VERSION
                ));
                tx.execute(
                    "INSERT INTO file_index VALUES (?,?,?,?)",
                    params![i.view, repo, scope, hash(format!("{repo}{meta}"))],
                )?;
            }
        }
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
