PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS views(view TEXT PRIMARY KEY,snapshot TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS packets(digest TEXT PRIMARY KEY,body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS links(view TEXT,digest TEXT,PRIMARY KEY(view,digest));
CREATE TABLE IF NOT EXISTS edges(view TEXT,src TEXT,kind TEXT,dst TEXT,body TEXT,PRIMARY KEY(view,src,kind,dst));
CREATE INDEX IF NOT EXISTS inbound ON edges(view,dst,kind);
CREATE TABLE IF NOT EXISTS file_index(view TEXT,repo TEXT,scope TEXT,digest TEXT,PRIMARY KEY(view,repo));
CREATE INDEX IF NOT EXISTS file_scope ON file_index(view,repo,scope);
