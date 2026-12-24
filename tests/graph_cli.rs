use serde_json::Value;
use std::{fs, path::Path, process::Command};
fn cli(root: &Path, args: &[&str], code: i32) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_agent-cli"))
        .args(["graph"])
        .args(args)
        .args(["--registry", "registry.toml", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(code),
        "{args:?} {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn workspace() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    let repo = r.join("src/alpha");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/alpha",
        ],
        &[
            "-c",
            "user.name=A",
            "-c",
            "user.email=a@example.org",
            "commit",
            "-qm",
            "init",
            "--allow-empty",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::write(
        r.join("registry.toml"),
        "[[repositories]]\nname='alpha'\nurl='https://github.com/example/alpha'",
    )
    .unwrap();
    fs::write(
        r.join("graph.toml"),
        "[[services]]\nrepo='alpha'\nkey='alpha'\ncontracts=['api.yaml']",
    )
    .unwrap();
    fs::write(repo.join("api.yaml"),"openapi: 3.0.3\nservers: [{url: /api}]\npaths:\n  /items/{id}:\n    get: {operationId: list}").unwrap();
    d
}
#[test]
fn graph_registry() {
    let d = workspace();
    let r = d.path();
    assert_eq!(cli(r, &["status"], 1)["freshness"], "missing");
    assert!(!r.join(".agent").exists());
    fs::write(
        r.join("agent.toml"),
        "[workspace]\nversion='1.0.0'\n[project]\nname='a'\nlanguage='en'",
    )
    .unwrap();
    cli(r, &["build"], 2);
}
#[test]
fn graph_verify() {
    let d = workspace();
    let r = d.path();
    cli(r, &["verify"], 2);
    let first = cli(r, &["build"], 0);
    assert!(
        first["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "operation:alpha:http:list")
    );
    cli(r, &["show", "service:alpha"], 0);
    let file = r.join("src/alpha/api.yaml");
    fs::write(
        &file,
        fs::read_to_string(&file).unwrap().replace("list", "find"),
    )
    .unwrap();
    cli(r, &["verify"], 0);
    assert_eq!(cli(r, &["status"], 1)["freshness"], "stale");
    let second = cli(r, &["build"], 0);
    assert_ne!(first["snapshotId"], second["snapshotId"]);
    cli(r, &["show", "operation:alpha:http:list"], 2);
}
#[test]
fn graph_clients() {
    let d = workspace();
    let r = d.path();
    let repo = r.join("src/alpha");
    fs::write(repo.join("gen.yaml"), "clients: {svc: client.yaml}").unwrap();
    fs::copy(repo.join("api.yaml"), repo.join("client.yaml")).unwrap();
    fs::write(
        repo.join("caller.yaml"),
        "swagger: '2.0'\npaths: {/send: {post: {operationId: send}}}",
    )
    .unwrap();
    fs::write(r.join("graph.toml"),"[[services]]\nrepo='alpha'\nkey='alpha'\ncontracts=['api.yaml']\n[[services]]\nrepo='alpha'\nkey='sender'\ncontracts=['caller.yaml']\ngenerator='gen.yaml'\nclients={svc='alpha'}").unwrap();
    let v = cli(r, &["build"], 0);
    let edges = v["edges"].as_array().unwrap();
    assert!(edges.iter().any(|e| e["type"] == "DECLARES_CLIENT"));
    assert!(!edges.iter().any(|e| e["type"] == "CALLS"));
    fs::remove_file(repo.join("api.yaml")).unwrap();
    let v = cli(r, &["build"], 1);
    assert!(
        !v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "DECLARES_CLIENT")
    );
}
#[test]
fn graph_checkout() {
    let d = workspace();
    let r = d.path();
    let repo = r.join("src/alpha");
    let other = r.join("src/worktrees/other");
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["worktree", "add", "--detach", "-q"])
            .arg(&other)
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        other.join("api.yaml"),
        "swagger: '2.0'\npaths: {/ping: {get: {operationId: ping}}}",
    )
    .unwrap();
    let a = cli(r, &["build"], 0);
    let b = cli(r, &["build", "--checkout", "alpha=src/worktrees/other"], 0);
    assert_ne!(a["snapshotId"], b["snapshotId"]);
    assert_eq!(a["snapshotId"], cli(r, &["status"], 0)["snapshotId"]);
    assert!(!b.to_string().contains("operation:alpha:http:list"));
    cli(r, &["build", "--checkout", "alpha=src/alpha"], 2);
    #[cfg(unix)]
    {
        fs::remove_file(repo.join("api.yaml")).unwrap();
        std::os::unix::fs::symlink(r.join("graph.toml"), repo.join("api.yaml")).unwrap();
        cli(r, &["build"], 2);
    }
}
#[test]
fn graph_manual() {
    use sha2::{Digest, Sha256};
    let d = workspace();
    let r = d.path();
    let repo = r.join("src/alpha");
    fs::write(repo.join("x.go"), "one").unwrap();
    let source = format!("{:x}", Sha256::digest("one"));
    let mut profile = fs::read_to_string(r.join("graph.toml")).unwrap();
    fs::write(repo.join("gen.yaml"), "clients: {self: client.yaml}").unwrap();
    fs::copy(repo.join("api.yaml"), repo.join("client.yaml")).unwrap();
    profile.push_str(&format!("\ngenerator='gen.yaml'\nclients={{self='alpha'}}\n[[calls]]\nfrom='operation:alpha:http:list'\ntarget='alpha'\nmethod='GET'\npath='/api/items/{{key}}'\nreason='confirmed'\nsources=[{{repo='alpha',file='x.go',line=1,hash='{source}'}}]"));
    fs::write(r.join("graph.toml"), profile).unwrap();
    let v = cli(r, &["callers", "operation:alpha:http:list"], 0);
    assert_eq!(v["edges"][0]["type"], "CALLS");
    fs::write(repo.join("client.yaml"), "openapi: 3.0.0\npaths: {}").unwrap();
    cli(r, &["build"], 1);
    fs::copy(repo.join("api.yaml"), repo.join("client.yaml")).unwrap();
    fs::write(repo.join("x.go"), "two").unwrap();
    let v = cli(r, &["build"], 1);
    assert_eq!(v["diagnostics"][0]["code"], "stale");
    assert!(
        !v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "CALLS")
    );
}
#[test]
fn graph_verify_corruption() {
    let d = workspace();
    let r = d.path();
    cli(r, &["build"], 0);
    let db = rusqlite::Connection::open(r.join(".agent/graph/graph.db")).unwrap();
    db.execute(
        "UPDATE packets SET body=json_set(body, '$.nodes',json('{}'))",
        [],
    )
    .unwrap();
    assert_eq!(cli(r, &["verify"], 1)["matches"], false);
}
#[test]
fn graph_query_limit() {
    let d = workspace();
    let r = d.path();
    let mut spec = "openapi: 3.0.0\npaths:\n".to_string();
    for j in 0..101 {
        spec += &format!("  /x{j}: {{get: {{operationId: query{j}}}}}\n");
    }
    fs::write(r.join("src/alpha/api.yaml"), spec).unwrap();
    let v = cli(r, &["show", "service:alpha"], 1);
    assert_eq!(v["nodes"].as_array().unwrap().len(), 100);
    assert_eq!(v["truncated"], true);
}
#[test]
fn graph_bad_binding() {
    let d = workspace();
    let r = d.path();
    fs::write(
        r.join("graph.toml"),
        "[[services]]\nrepo='alpha'\nkey='alpha'\ncontracts=['api.yaml']\nclients={broken='alpha'}",
    )
    .unwrap();
    cli(r, &["build"], 2);
}
#[test]
fn graph_preserves_foreign_database() {
    let d = workspace();
    let r = d.path();
    let path = r.join(".agent/graph/graph.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE packets(digest TEXT PRIMARY KEY,body TEXT);INSERT INTO packets VALUES ('foreign','keep');").unwrap();
    cli(r, &["build"], 2);
    assert_eq!(
        db.query_row("SELECT body FROM packets", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "keep"
    );
}
#[test]
fn graph_verify_edges() {
    let d = workspace();
    let r = d.path();
    cli(r, &["build"], 0);
    let db = rusqlite::Connection::open(r.join(".agent/graph/graph.db")).unwrap();
    db.execute("DELETE FROM edges", []).unwrap();
    assert_eq!(cli(r, &["verify"], 1)["matches"], false);
}
#[test]
fn graph_external_reference() {
    let d = workspace();
    let r = d.path();
    fs::write(r.join("src/alpha/api.yaml"),"openapi: 3.0.0\npaths: {/ping: {get: {responses: {'200': {$ref: 'https://host/spec?token=CANARY'}}}}}").unwrap();
    let v = cli(r, &["build"], 1);
    assert!(!v.to_string().contains("CANARY"));
    let bytes = fs::read(r.join(".agent/graph/graph.db")).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("CANARY"));
}
fn flutter() -> tempfile::TempDir {
    let d = workspace();
    let r = d.path();
    let repo = r.join("src/alpha");
    let mut cfg = fs::read_to_string(r.join("graph.toml")).unwrap();
    cfg.push_str("\n[[applications]]\nrepo='alpha'\nkey='demo'\ncontract='api.yaml'\nprovider='alpha'\nfiles=['app.dart']");
    fs::write(r.join("graph.toml"), cfg).unwrap();
    fs::write(repo.join("app.dart"),r#"
final routes = [GoRoute(path:'/start',builder:(_,s)=>const ItemScreen()),GoRoute(path:'/detail', builder:(_,s)=>const ItemScreen())];
class ItemScreen extends StatefulWidget {}
class _State extends State<ItemScreen> {
 late final ItemBloc _bloc;
 void initState(){_bloc=ItemBloc()..add(const Opened());}
 void refresh(){_bloc.add(const Reload());}
}
class ItemBloc extends Bloc<ItemEvent,ItemState>{
 final ItemRepository _repo;
 ItemBloc(){on<Opened>(_load);on<Reload>(_load);}
 void _load(){_repo.fetch();}
}
class ItemRepository{
 final Client _api;
 void fetch(){_api.loadItem();}
 void unrelated(){_api.other();}
}
class Client {
 void loadItem()=>_loadItem();
 @GET(path:'/items/{key}')
 void _loadItem();
 @POST(path:'/items')
 void other();
}
"#).unwrap();
    d
}
#[test]
fn graph_flutter() {
    let d = flutter();
    let r = d.path();
    let v = cli(r, &["callers", "operation:alpha:http:list"], 0);
    let nodes = v["nodes"].as_array().unwrap();
    let screens = nodes
        .iter()
        .filter(|n| n["type"] == "Screen")
        .collect::<Vec<_>>();
    assert_eq!(screens.len(), 1, "{v}");
    assert_eq!(
        screens[0]["properties"]["routes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(nodes.iter().filter(|n| n["type"] == "Action").count(), 2);
    assert_eq!(v["edges"].as_array().unwrap().len(), 4);
}
#[test]
fn graph_flutter_receiver() {
    let d = flutter();
    let r = d.path();
    let path = r.join("src/alpha/app.dart");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("_bloc.add(const Reload());", "list.add(const Reload());"),
    )
    .unwrap();
    let v = cli(r, &["callers", "operation:alpha:http:list"], 0);
    assert!(!v.to_string().contains("Reload"));
}
#[test]
fn graph_flutter_scope() {
    let d = flutter();
    let r = d.path();
    let path = r.join("graph.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("files=['app.dart']", "files=[]\n[[applications]]\nrepo='alpha'\nkey='other'\nprovider='alpha'\ncontract='api.yaml'\nfiles=['app.dart']"),
    )
    .unwrap();
    let v = cli(r, &["build"], 0);
    assert!(!v.to_string().contains("screen:demo:"));
    assert!(v.to_string().contains("screen:other:"));
}
#[test]
fn graph_drift() {
    let d = flutter();
    let r = d.path();
    let path = r.join("src/alpha/app.dart");
    let mut app = fs::read_to_string(&path).unwrap().replace(
        "_api.loadItem();",
        "_api.loadItem(); db.itemDao.get(); db.itemDao.put();",
    );
    app = app.replace("final Client _api;", "final Client _api; final Local db;");
    app += r#"
@DriftDatabase(tables:[Items],daos:[ItemDao])
class Local extends _$Local {}
class Items extends Table {
 TextColumn get key => text()();
 TextColumn get payload => text().nullable()();
 Set<Column> get primaryKey => {key};
}
class Other extends Table {}
class ItemDao extends DatabaseAccessor<Local> {
 void get()=>select(items).get();
 void put()=>into(items).insertOnConflictUpdate(row);
 void observe()=>select(items).watch();
 void clear()=>delete(items).go();
}
"#;
    fs::write(&path, &app).unwrap();
    let cfg = r.join("graph.toml");
    fs::write(
        &cfg,
        format!(
            "[databases]\ndemo='Local'\n{}",
            fs::read_to_string(&cfg).unwrap()
        ),
    )
    .unwrap();
    let v = cli(r, &["build"], 0);
    let tables = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["type"] == "Model")
        .collect::<Vec<_>>();
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0]["properties"]["pk"][0], "key");
    let data = cli(
        r,
        &["show", tables[0]["id"].as_str().unwrap(), "--view", "data"],
        0,
    );
    for ty in ["READS", "WRITES"] {
        assert_eq!(
            data["edges"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["type"] == ty)
                .count(),
            2,
            "{data}"
        );
    }
    assert!(!data.to_string().contains("WATCHES"));
    fs::write(&path, app.replace("final Local db;", "final Other db;")).unwrap();
    let foreign = cli(r, &["build"], 1);
    assert!(!foreign.to_string().contains("WRITES"));
    fs::write(
        &path,
        app.replace(
            "db.itemDao.get(); db.itemDao.put();",
            "db.itemDao.observe(); db.itemDao.clear();",
        ),
    )
    .unwrap();
    let updated = cli(r, &["build"], 0);
    assert!(updated.to_string().contains("WATCHES"));
    assert!(updated.to_string().contains("delete"));
    assert!(!updated.to_string().contains("READS"));
}
#[test]
fn graph_ignore_literals() {
    let d = flutter();
    let r = d.path();
    let path = r.join("src/alpha/app.dart");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(
            "_bloc.add(const Reload());",
            "print('_bloc.add(const Reload())');",
        ),
    )
    .unwrap();
    let v = cli(r, &["callers", "operation:alpha:http:list"], 0);
    assert!(!v.to_string().contains("Reload"));
}
#[test]
fn graph_packet() {
    let d = workspace();
    let r = d.path();
    cli(r, &["build"], 0);
    let db = rusqlite::Connection::open(r.join(".agent/graph/graph.db")).unwrap();
    let raw: String = db
        .query_row("SELECT body FROM packets", [], |row| row.get(0))
        .unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["repo"], "alpha");
    assert!(v["localEdges"].is_object());
    assert_eq!(v["inputDigest"].as_str().unwrap().len(), 64);
}
#[test]
fn graph_concurrent_publish() {
    let d = workspace();
    let r = d.path();
    cli(r, &["build"], 0);
    fs::write(
        r.join("src/alpha/api.yaml"),
        "swagger: '2.0'\npaths: {/ping: {get: {operationId: ping}}}",
    )
    .unwrap();
    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let joins = ["build", "coverage", "build", "status"].map(|action| {
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                if action == "status" {
                    let result = Command::new(env!("CARGO_BIN_EXE_agent-cli"))
                        .args(["graph", "status", "--json", "--registry", "registry.toml"])
                        .current_dir(r)
                        .output()
                        .unwrap();
                    assert!(matches!(result.status.code(), Some(0 | 1)));
                    None
                } else {
                    Some(cli(r, &[action], 0)["snapshotId"].clone())
                }
            })
        });
        let ids = joins
            .into_iter()
            .filter_map(|j| j.join().unwrap())
            .collect::<Vec<_>>();
        assert!(ids.iter().all(|i| i == &ids[0]));
    });
    cli(r, &["verify"], 0);
}

#[test]
fn graph_visualize_screen() {
    let dir = flutter();
    let root = dir.path();
    let render = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_agent-cli"))
            .args([
                "graph",
                "visualize",
                "--screen",
                name,
                "--registry",
                "registry.toml",
            ])
            .current_dir(root)
            .output()
            .unwrap()
    };
    let out = render("ItemScreen");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let path = String::from_utf8(out.stdout).unwrap();
    let html = fs::read_to_string(root.join(path.trim())).unwrap();
    for token in [
        "Opened",
        "Reload",
        "operation:alpha:http:list",
        "app.dart",
        "snapshotId",
    ] {
        assert!(html.contains(token), "{token}");
    }
    assert!(!html.contains("operation:alpha:http:create"));
    let v = cli(root, &["visualize", "--screen", "ItemScreen"], 0);
    assert_eq!(render(v["start"].as_str().unwrap()).stdout, path.as_bytes());
    assert_eq!(
        cli(root, &["visualize", "--screen", "Absent"], 2)["error"],
        "unknown_id"
    );
    let file = root.join("src/alpha/app.dart");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("/start", "/</script><img>"),
    )
    .unwrap();
    assert!(render("ItemScreen").status.success());
    let updated = fs::read_to_string(root.join(path.trim())).unwrap();
    assert_ne!(html, updated);
    assert!(!updated.contains("</script><img>"));
    assert!(updated.contains(r"\u003c/script>"));
}

#[test]
fn graph_visualize_ambiguous_screen() {
    let dir = flutter();
    let root = dir.path();
    let path = root.join("graph.toml");
    let config = fs::read_to_string(&path).unwrap();
    let (_, app) = config.split_once("[[applications]]").unwrap();
    fs::write(
        &path,
        format!(
            "{config}\n[[applications]]{}",
            app.replace("'demo'", "'second'")
        ),
    )
    .unwrap();
    let result = cli(root, &["visualize", "--screen", "ItemScreen"], 2);
    assert_eq!(result["error"], "ambiguous_screen");
    let result = cli(
        root,
        &["visualize", "--screen", "screen:demo:app.dart:ItemScreen"],
        0,
    );
    assert_eq!(result["nodes"].as_array().unwrap().len(), 4);
}

fn orm() -> tempfile::TempDir {
    let dir = workspace();
    let r = dir.path();
    let cfg = r.join("graph.toml");
    fs::write(&cfg,format!("{}\n[services.typeorm]\ndatabase='store'\nschema='public'\nnaming='default'\nfiles=['model.ts']\noperations=[]\n",fs::read_to_string(&cfg).unwrap())).unwrap();
    fs::write(r.join("src/alpha/model.ts"),r#"
import {Entity, PrimaryColumn, JoinColumn, ManyToOne, ManyToMany, JoinTable} from 'typeorm';
@Entity()
export class Item {
 @PrimaryColumn() id: string;
 @ManyToMany(() => Item)
 @JoinTable({name:'item_link',joinColumn:{name:'left_id',referencedColumnName:'id'},inverseJoinColumn:{name:'right_id',referencedColumnName:'id'}})
 related: Item[];
}
@Entity()
export class ItemLink {
 @PrimaryColumn({name:'left_id',type:'uuid'}) leftId: string;
 @PrimaryColumn({name:'right_id',type:'uuid'}) rightId: string;
 @ManyToOne(()=> Item)
 @JoinColumn({name:'left_id'}) left: Item;
 @ManyToOne(()=> Item)
 @JoinColumn({name:'right_id'}) right: Item;
}
"#).unwrap();
    dir
}

#[test]
fn graph_typeorm_schema() {
    let dir = orm();
    let root = dir.path();
    let key = "model:postgres:store:public:item_link";
    let v = cli(root, &["show", key, "--view", "schema"], 0);
    let model = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == key)
        .unwrap();
    assert_eq!(
        model["properties"]["pk"],
        serde_json::json!(["left_id", "right_id"])
    );
    let edges = v["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["type"], "REFERENCES");
    assert_eq!(edges[0]["proofs"].as_array().unwrap().len(), 2);
    let file = root.join("src/alpha/model.ts");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("right_id", "other_id"),
    )
    .unwrap();
    let changed = cli(root, &["build"], 0);
    assert_ne!(changed["snapshotId"], v["snapshotId"]);
    assert!(!changed.to_string().contains("right_id"));
}
#[test]
fn graph_typeorm_conflict() {
    let d = orm();
    let path = d.path().join("src/alpha/model.ts");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replacen("right_id", "unknown", 1),
    )
    .unwrap();
    let v = cli(d.path(), &["build"], 1);
    assert!(
        v["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "conflict")
    );
}
#[test]
fn graph_typeorm_default_join() {
    let d = orm();
    let path = d.path().join("src/alpha/model.ts");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("left_id", "leftId")
        .replace("@JoinColumn({name:'leftId'})", "@JoinColumn()");
    fs::write(&path, text).unwrap();
    let v = cli(d.path(), &["build"], 0);
    assert!(
        v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "REFERENCES" && e["proofs"].as_array().unwrap().len() == 2)
    );
}
#[test]
fn graph_typeorm_operations() {
    let d = orm();
    let root = d.path();
    let cfg = root.join("graph.toml");
    fs::write(
        &cfg,
        fs::read_to_string(&cfg)
            .unwrap()
            .replace("operations=[]", "operations=['Api.load','Api.edit']")
            .replace("['model.ts']", "['model.ts','api.ts','db.ts']"),
    )
    .unwrap();
    fs::write(root.join("src/alpha/api.yaml"),"openapi: 3.0.3\nservers: [{url: /api}]\npaths:\n  /items/me:\n    get: {operationId: Api.load}\n    put: {operationId: Api.edit}").unwrap();
    fs::write(root.join("src/alpha/db.ts"),"import {DataSource} from 'typeorm'; export const withReadEm = fn => fn(AppDataSource.manager); export const AppDataSource = new DataSource();").unwrap();
    let path = root.join("src/alpha/api.ts");
    let src = r#"
import {JsonController, Get, Put} from 'routing-controllers';
import {EntityManager} from 'typeorm';
import {withReadEm,AppDataSource} from './db';
import {Item,ItemLink} from './model';
@JsonController('/items')
export class Api{
 constructor(private service:Service){}
 @Get('/me') load(){return this.service.read();}
 @Put('/me') edit(){return AppDataSource.transaction(async tx=>tx.save(Item, data));}
}
class Service{
 read(){return withReadEm(async em=>this.find(em));}
 find(tx:EntityManager){
  const example="tx.save(Item,data)";
  other.save(Item,data);
  tx.createQueryBuilder(ItemLink,'l');
  tx.count(ItemLink,{where:{leftId:id}});
  tx.count(ItemLink,{where:{rightId:id}});
  tx.findOne(Item,{relations:{related:true}});
  return tx.createQueryBuilder(ItemLink,'l').innerJoinAndSelect('l.left','i').getMany();
 }
 unused(){return withReadEm(em=>em.save(Item,data));}
}
"#;
    fs::write(&path, src).unwrap();
    let get = "operation:alpha:http:Api.load";
    let v = cli(root, &["show", get, "--depth", "1"], 0);
    let edges = v["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().all(|e| e["type"] == "READS"));
    let edge = edges
        .iter()
        .find(|e| e["to"].as_str().unwrap().ends_with(":item_link"))
        .unwrap();
    assert_eq!(edge["proofs"].as_array().unwrap().len(), 4);
    let put = cli(
        root,
        &["show", "operation:alpha:http:Api.edit", "--depth", "1"],
        0,
    );
    assert_eq!(put["edges"][0]["type"], "WRITES");
    fs::write(
        &path,
        src.replace("tx.count(ItemLink,{where:{rightId:id}});", ""),
    )
    .unwrap();
    let changed = cli(root, &["show", get, "--depth", "1"], 0);
    assert!(!changed["edges"].to_string().contains("rightId"));
    for invalid in [
        format!("import {{Item}} from './other';\n{src}"),
        src.replace("related:true", "missing:true"),
        src.replace("@Get('/me')", "@Get('/moved')"),
        src.replace("this.find(em)", "this.read()"),
    ] {
        fs::write(&path, invalid).unwrap();
        let bad = cli(root, &["build"], 1);
        assert!(
            bad["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["item"] == get)
        );
    }
    fs::write(&path, src).unwrap();
    fs::write(
        root.join("src/alpha/db.ts"),
        "// export const withReadEm = fn => fn(AppDataSource.manager);
export const AppDataSource = new DataSource();",
    )
    .unwrap();
    let bad = cli(root, &["show", get], 1);
    assert!(bad["edges"].as_array().unwrap().is_empty());
    for body in [
        "export const withReadEm=fn=>ignore(AppDataSource.manager); export const AppDataSource = new DataSource();",
        "import {AppDataSource} from './missing'; export const withReadEm=fn=>fn(AppDataSource.manager);",
    ] {
        fs::write(
            root.join("src/alpha/db.ts"),
            format!("import {{DataSource}} from 'typeorm'; {body}"),
        )
        .unwrap();
        let bad = cli(root, &["show", get], 1);
        assert!(bad["edges"].as_array().unwrap().is_empty());
    }
}
#[test]
fn graph_typeorm_visualize() {
    let d = flutter();
    let root = d.path();
    let cfg = root.join("graph.toml");
    fs::write(&cfg,fs::read_to_string(&cfg).unwrap().replace("[[applications]]","[services.typeorm]\ndatabase='store'\nschema='public'\nnaming='default'\nfiles=['api.ts','db.ts']\noperations=['Api.load']\n[[applications]]")).unwrap();
    let api = root.join("src/alpha/api.yaml");
    fs::write(
        &api,
        fs::read_to_string(&api)
            .unwrap()
            .replace("operationId: list", "operationId: Api.load"),
    )
    .unwrap();
    fs::write(
        root.join("src/alpha/db.ts"),
        "import {DataSource} from 'typeorm'; export const withReadEm = fn => fn(AppDataSource.manager); export const AppDataSource = new DataSource();",
    )
    .unwrap();
    fs::write(
        root.join("src/alpha/api.ts"),
        r#"
import {JsonController, Get} from 'routing-controllers';
import {Entity, PrimaryColumn} from 'typeorm';
import {withReadEm} from './db';
@Entity() export class Record { @PrimaryColumn() id:string; }
@JsonController('/items') export class Api {
 @Get('/{id}') load(){return withReadEm(em=>em.findOne(Record,{where:{id:1}}));}
}
"#,
    )
    .unwrap();
    let v = cli(root, &["visualize", "--screen", "ItemScreen"], 0);
    let model = "model:postgres:store:public:record";
    assert!(
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == model)
    );
    let reverse = cli(root, &["callers", model, "--depth", "3"], 0);
    assert!(
        reverse["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == v["start"])
    );
}
#[test]
fn graph_typeorm_bad_pair() {
    let d = orm();
    let path = d.path().join("src/alpha/model.ts");
    let text = fs::read_to_string(&path).unwrap();
    for bad in [
        text.replacen("right_id", "left_id", 1),
        text.replacen(
            "referencedColumnName:'id'",
            "referencedColumnName:'missing'",
            1,
        ),
    ] {
        fs::write(&path, bad).unwrap();
        let v = cli(d.path(), &["build"], 1);
        assert!(
            v["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "conflict")
        );
    }
}

fn auto_workspace() -> tempfile::TempDir {
    let d = workspace();
    fs::write(d.path().join("graph.toml"), "[discovery]\nmode='auto'").unwrap();
    d
}
#[test]
fn graph_auto_registry() {
    let d = auto_workspace();
    let root = d.path();
    let ws = root.join("alpha");
    fs::create_dir(&ws).unwrap();
    fs::rename(root.join("src"), ws.join("src")).unwrap();
    let repo = ws.join("src/alpha");
    for (file, name) in [
        ("registry.toml", "agent.toml"),
        ("graph.toml", "graph.toml"),
    ] {
        fs::rename(root.join(file), repo.join(name)).unwrap();
    }
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_agent-cli"))
            .current_dir(&ws)
            .args(["graph", "build", "--json"])
            .output()
            .unwrap()
    };
    let result = run();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    fs::write(
        repo.join("graph.toml"),
        "services=[]\n[discovery]\nmode='auto'",
    )
    .unwrap();
    assert_eq!(run().status.code(), Some(2));
    fs::write(repo.join("graph.toml"), "[discovery]\nmode='auto'").unwrap();
    fs::write(
        repo.join("agent.toml"),
        "[[repositories]]\nname='alpha'\nurl='https://github.com/wrong/alpha'",
    )
    .unwrap();
    assert_eq!(run().status.code(), Some(2));
}
#[test]
fn graph_auto_inventory() {
    let d = auto_workspace();
    let r = d.path();
    let repo = r.join("src/alpha");
    fs::create_dir(r.join("src/elsewhere")).unwrap();
    fs::write(r.join("src/elsewhere/agent.toml"), "broken").unwrap();
    fs::write(repo.join(".gitignore"), "ignored.ts").unwrap();
    fs::create_dir(repo.join("tests")).unwrap();
    for f in ["ignored.ts", "tests/test.ts", "secret.env", "source.ts"] {
        fs::write(repo.join(f), "export class Example{}").unwrap();
    }
    let v = cli(r, &["build"], 0);
    assert_eq!(v["coverage"]["unregistered"][0], "elsewhere");
    assert_eq!(v["inputs"]["alpha"]["files"].as_object().unwrap().len(), 2);
    fs::write(repo.join("ignored.ts"), "changed").unwrap();
    assert_eq!(cli(r, &["status"], 0)["freshness"], "fresh");
    fs::rename(repo.join("source.ts"), repo.join("moved.ts")).unwrap();
    assert_eq!(cli(r, &["status"], 1)["freshness"], "stale");
    fs::remove_file(repo.join("moved.ts")).unwrap();
    assert_ne!(cli(r, &["build"], 0)["snapshotId"], v["snapshotId"]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(r.join("registry.toml"), repo.join("bad.ts")).unwrap();
        assert_eq!(cli(r, &["build"], 2)["error"], "invalid_path");
    }
}
#[test]
fn graph_auto_contracts() {
    let d = auto_workspace();
    let r = d.path();
    let p = r.join("src/alpha/openapi.json");
    fs::write(&p,r#"{"openapi":"3.0.3","servers":[{"url":"/api"}],"paths":{"/items/{id}":{"get":{"operationId":"list"}}}}"#).unwrap();
    let v = cli(r, &["show", "service:alpha"], 0);
    assert_eq!(v["edges"][0]["proofs"].as_array().unwrap().len(), 2);
    fs::write(
        p,
        "swagger: '2.0'\npaths: {/other: {get: {operationId: list}}}",
    )
    .unwrap();
    assert!(cli(r, &["build"], 1).to_string().contains("conflict"));
}
#[test]
fn graph_auto_clients() {
    let d = auto_workspace();
    let r = d.path();
    let p = r.join("src/alpha");
    fs::create_dir_all(p.join("api/clients")).unwrap();
    fs::rename(p.join("api.yaml"), p.join("api/clients/catalog.yaml")).unwrap();
    fs::write(
        p.join("catalog-gen.yaml"),
        "clients: {catalog: api/clients/catalog.yaml}",
    )
    .unwrap();
    fs::write(
        r.join("graph.toml"),
        "[discovery]\nmode='auto'\n[discovery.clients.alpha]\ncatalog='alpha'",
    )
    .unwrap();
    let v = cli(r, &["show", "service:alpha"], 1);
    assert_eq!(v["edges"], serde_json::json!([]));
}
fn auto_flutter() -> tempfile::TempDir {
    let d = flutter();
    let r = d.path();
    let p = r.join("src/alpha");
    fs::write(
        r.join("graph.toml"),
        "[discovery]\nmode='auto'\n[discovery.applications.alpha]\nkey='demo'\nprovider='alpha'",
    )
    .unwrap();
    fs::write(
        p.join("pubspec.yaml"),
        "name: demo\ndependencies:\n  flutter: {sdk: flutter}",
    )
    .unwrap();
    fs::create_dir(p.join("lib")).unwrap();
    fs::rename(p.join("app.dart"), p.join("lib/app.dart")).unwrap();
    let path = p.join("lib/app.dart");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(
            "void refresh()",
            "Widget build(context)=>Refresh(onRefresh:refresh); void refresh()",
        ),
    )
    .unwrap();
    d
}
#[test]
fn graph_auto_routes() {
    let d = auto_flutter();
    let r = d.path();
    let p = r.join("src/alpha/lib");
    fs::write(p.join("b.dart"), "class Detail extends StatelessWidget {}").unwrap();
    fs::write(p.join("a.dart"),r#"import 'b.dart' as b;
 class Detail extends StatelessWidget {}
 class UnusedScreen extends StatelessWidget {}
 final routes=[GoRoute(path:'/a',builder:(_,s)=>Detail(),routes:[GoRoute(path:'b',pageBuilder:(_,s)=>Page(child:b.Detail()))])];"#).unwrap();
    let v = cli(r, &["screens"], 1);
    let screens = v["screens"].as_array().unwrap();
    assert_eq!(screens.len(), 3);
    assert_eq!(screens[1]["routes"][1], "/start");
    assert_eq!(screens[2]["routes"][0], "/a/b");
}
#[test]
fn graph_auto_actions() {
    let d = auto_flutter();
    let r = d.path();
    fs::write(r.join("src/alpha/lib/view.dart"),r#"import 'app.dart';
 class Feed extends StatelessWidget {
 Widget build(context)=>Provider(create:(_)=>ListCubit()..load(), child:Refresh(onRefresh:()=>context.read<ListCubit>().load()));}
 class ListCubit { final ItemRepository _repo; void load(){ _repo.fetch(); } }
 final route=GoRoute(path:'/feed',builder:(_,s)=>Feed());"#).unwrap();
    let v = cli(r, &["coverage"], 1);
    assert_eq!(v["uses"].as_array().unwrap().len(), 4);
    assert!(v.to_string().contains("missing_provider_contract"));
}
#[test]
fn graph_auto_typeorm() {
    let d = orm();
    let r = d.path();
    let p = r.join("src/alpha");
    fs::write(r.join("graph.toml"),"[discovery]\nmode='auto'\n[discovery.postgres.alpha]\nroute_prefix='/api'\ndatabase='store'\nschema='public'\nnaming='default'").unwrap();
    fs::write(
        p.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@data/*":["./*"]}}}"#,
    )
    .unwrap();
    fs::write(p.join("other.ts"), "export class Item {}").unwrap();
    let controller = r#"
 import {JsonController, Get} from 'routing-controllers';
 import {DataSource} from 'typeorm';
 import {Item} from '@data/model';
 export const AppDataSource = new DataSource();
 export const withReadEm = fn => fn(AppDataSource.manager);
 @JsonController('/items')
 export class Api{
 @Get('/:id') load(){return withReadEm(em=>em.findOne(Item,{}));}
 }"#;
    fs::write(p.join("api.ts"), controller).unwrap();
    let v = cli(r, &["show", "operation:alpha:http:list"], 0);
    assert!(
        v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "READS" && e["to"] == "model:postgres:store:public:item")
    );
    fs::write(p.join("other.ts"), controller).unwrap();
    let v = cli(r, &["build"], 1);
    assert!(v.to_string().contains("ambiguous_handler"));
    assert!(
        !v["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "READS")
    );
}
#[test]
fn graph_auto_typeorm_without_provider() {
    let d = orm();
    let r = d.path();
    fs::write(r.join("graph.toml"), "[discovery]\nmode='auto'").unwrap();
    fs::remove_file(r.join("src/alpha/api.yaml")).unwrap();
    let v = cli(r, &["build"], 0);
    assert!(
        v["nodes"]
            .to_string()
            .contains("model:postgres:alpha:public:item")
    );
    assert!(!v["edges"].to_string().contains("EXPOSES"));
}
#[test]
fn graph_auto_incremental() {
    let d = auto_flutter();
    let r = d.path();
    let p = r.join("src/alpha/lib/added.dart");
    let cold = cli(r, &["build"], 1);
    let warm = cli(r, &["build"], 1);
    assert_eq!(cold["edges"], warm["edges"]);
    assert_eq!(warm["coverage"]["counters"]["parsedFiles"], 0);
    fs::write(&p,"class Added extends StatelessWidget {} final route=GoRoute(path:'/new',builder:(_,s)=>Added());").unwrap();
    let next = cli(r, &["build"], 1);
    assert_eq!(next["coverage"]["counters"]["parsedFiles"], 1);
    assert!(next["nodes"].to_string().contains("Added"));
    assert_eq!(cli(r, &["verify"], 1)["matches"], true);
    fs::remove_file(p).unwrap();
    let v = cli(r, &["build"], 1);
    assert_eq!(v["coverage"]["counters"]["removedFiles"], 1);
    assert_eq!(v["edges"], cold["edges"]);
    assert_eq!(v["evidence"], cold["evidence"]);
}
#[test]
fn graph_auto_race() {
    let d = auto_workspace();
    let r = d.path();
    let cold = cli(r, &["build"], 0);
    let repo = r.join("src/alpha");
    assert!(
        Command::new("git")
            .current_dir(repo)
            .args([
                "-c",
                "user.name=A",
                "-c",
                "user.email=a@example.org",
                "commit",
                "-qm",
                "next",
                "--allow-empty"
            ])
            .status()
            .unwrap()
            .success()
    );
    let v = cli(r, &["build"], 0);
    assert_ne!(v["evidence"], cold["evidence"]);
    assert_eq!(v["coverage"]["counters"]["parsedFiles"], 0);
    assert_eq!(cli(r, &["verify"], 0)["matches"], true);
}
#[test]
fn graph_auto_coverage() {
    let d = auto_workspace();
    let r = d.path();
    let p = r.join("src/alpha/api.yaml");
    let spec = (0..150).fold("openapi: 3.0.3\npaths:\n".to_string(), |s, n| {
        s + &format!("  /n{n}: {{get: {{operationId: op{n}}}}}\n")
    });
    fs::write(&p, &spec).unwrap();
    let first = cli(r, &["show", "service:alpha"], 1);
    let cursor = first["nextCursor"].as_str().unwrap();
    let args = ["show", "service:alpha", "--cursor", cursor];
    let second = cli(r, &args, 0);
    assert_eq!(second["selectionCompleteness"], "complete");
    let mut ids = std::collections::BTreeSet::new();
    for page in [&first, &second] {
        for e in page["edges"].as_array().unwrap() {
            assert!(ids.insert(e["id"].as_str().unwrap()));
            for field in ["from", "to"] {
                assert!(
                    page["nodes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|n| n["id"] == e[field])
                );
            }
        }
    }
    assert_eq!(ids.len(), 150);
    fs::write(p, spec + "  /extra: {post: {operationId: extra}}").unwrap();
    assert_eq!(cli(r, &args, 2)["error"], "invalid_cursor");
}
#[test]
fn graph_auto_import_boundary() {
    let d = auto_flutter();
    let r = d.path();
    let p = r.join("src/alpha/lib");
    fs::write(
        p.join("extra.dart"),
        "class Detail extends StatelessWidget {}",
    )
    .unwrap();
    let route = "final route=GoRoute(path:'/extra',builder:(_,s)=>Detail());";
    fs::write(p.join("route.dart"), route).unwrap();
    let missing = cli(r, &["screens"], 1);
    assert!(!missing["screens"].to_string().contains("Detail"));
    fs::write(
        p.join("route.dart"),
        format!("import 'extra.dart';\n{route}"),
    )
    .unwrap();
    let linked = cli(r, &["screens"], 1);
    assert!(linked["screens"].to_string().contains("Detail"));
    fs::write(
        p.join("route.dart"),
        format!(
            "import 'extra.dart' as b;\n{}",
            route.replace("Detail()", "b.Detail()")
        ),
    )
    .unwrap();
    assert!(
        cli(r, &["screens"], 1)["screens"]
            .to_string()
            .contains("Detail")
    );
    fs::write(
        p.join("route.dart"),
        format!("import 'package:another/extra.dart';\n{route}"),
    )
    .unwrap();
    assert!(
        !cli(r, &["screens"], 1)["screens"]
            .to_string()
            .contains("Detail")
    );
}
#[test]
fn graph_auto_bad_contract() {
    let d = auto_workspace();
    let r = d.path();
    fs::write(r.join("src/alpha/openapi.yaml"), "paths: [").unwrap();
    assert!(
        cli(r, &["coverage"], 1)
            .to_string()
            .contains("invalid_contract")
    );
}
#[test]
fn graph_auto_relative_client() {
    let d = auto_workspace();
    let r = d.path();
    let p = r.join("src/alpha");
    fs::write(p.join("catalog-gen.yaml"), "clients: {catalog: ./api.yaml}").unwrap();
    fs::write(
        r.join("graph.toml"),
        "[discovery]\nmode='auto'\n[discovery.clients.alpha]\ncatalog='alpha'",
    )
    .unwrap();
    let v = cli(r, &["build"], 1);
    assert_eq!(v["edges"], serde_json::json!([]));
    assert_eq!(v["uses"][0]["status"], "missing_provider_contract");
}
#[test]
fn graph_auto_ref_scope() {
    let d = auto_workspace();
    let r = d.path();
    fs::write(r.join("src/alpha/api.yaml"),"openapi: 3.0.3\npaths:\n  /items:\n    get: {operationId: list, responses: {'200': {$ref: '#/components/responses/Absent'}}}\n  /ok:\n    get: {operationId: ok}").unwrap();
    let v = cli(r, &["show", "operation:alpha:http:list"], 1);
    assert_eq!(v["diagnostics"][0]["code"], "unresolved_ref");
    assert_eq!(
        cli(r, &["show", "operation:alpha:http:ok"], 0)["projectCompleteness"],
        "partial"
    );
}
#[test]
fn graph_auto_prefix() {
    let d = orm();
    let r = d.path();
    let p = r.join("src/alpha");
    fs::write(r.join("graph.toml"), "[discovery]\nmode='auto'").unwrap();
    fs::write(p.join("api.ts"),"import {JsonController, Get} from 'routing-controllers'; @JsonController('/items') export class Api { @Get('/:id') load(){} }").unwrap();
    let v = cli(r, &["build"], 1);
    assert!(v.to_string().contains("route_prefix_mismatch"));
}
#[test]
fn graph_auto_dead_callback() {
    let d = auto_flutter();
    let r = d.path();
    let p = r.join("src/alpha/lib/extra.dart");
    fs::write(p,"class Detail extends StatelessWidget {Widget build(context)=>Text('x'); void unused(){context.read<ItemCubit>().load();}}\n final r=GoRoute(path:'/extra',builder:(_,s)=>Detail());").unwrap();
    let v = cli(r, &["screens"], 1);
    let row = v["screens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["class"] == "Detail")
        .unwrap();
    assert_eq!(row["actionCount"], 0);
}
#[test]
fn graph_auto_waterfall_limit() {
    let d = auto_flutter();
    let r = d.path();
    let p = r.join("src/alpha/lib/extra.dart");
    let mut src = String::from("class Detail extends StatelessWidget {Widget build(context){");
    for j in 0..110 {
        src.push_str(&format!("context.read<ItemCubit>().load{j}();"));
    }
    src.push_str("return Text('x');}} final r=GoRoute(path:'/extra',builder:(_,s)=>Detail());");
    fs::write(p, src).unwrap();
    let v = cli(r, &["visualize", "--screen", "Detail"], 1);
    assert_eq!(v["truncated"], true);
    assert!(v["continueAt"].as_str().unwrap().starts_with("action:"));
    let target = v["continueAt"].as_str().unwrap();
    assert!(cli(r, &["show", target], 1)["start"] == target);
}
