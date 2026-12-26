//! The same expectations on a real PostgreSQL and a real SQL Server.
//!
//! `bash scripts/test_databases.sh start` starts both. Then run
//! `cargo test -p mom-database-connector --features odbc --test real_databases`.
//! Other servers can be named with MOM_TEST_POSTGRESQL and MOM_TEST_SQL_SERVER: connection strings
//! of an administrator, without a database. Every test makes and drops its own database.
#![cfg(feature = "odbc")]
mod sample;

use std::time::{Duration, Instant};

use mom_database_connector::{
    ReadError,
    database::{Database, Session},
    mapping::{EntityKind, Mapping},
    odbc::{Dialect, Odbc},
    records::Source,
};
use odbc_api::{Connection, ConnectionOptions, Cursor, Error, environment};
use sample::{mapping, window};
use serde_json::{Value, json};

const LIMIT: Duration = Duration::from_secs(8);

struct Server {
    dialect: Dialect,
    admin: String,
    name: String,
}

fn connect(text: &str) -> Connection<'static> {
    environment()
        .unwrap()
        .connect_with_connection_string(text, ConnectionOptions::default())
        .unwrap()
}

fn execute(connection: &Connection<'_>, sql: &str) -> Result<(), Error> {
    connection.execute(sql, (), Some(30)).map(|_| ())
}

fn single(connection: &Connection<'_>, sql: &str) -> String {
    let mut cursor = connection.execute(sql, (), Some(30)).unwrap().unwrap();
    let mut text = Vec::new();
    let mut row = cursor.next_row().unwrap().unwrap();
    row.get_text(1, &mut text).unwrap();
    String::from_utf8(text).unwrap()
}

/// Changes names of the shared rows to the quoted, schema-qualified ones.
fn rows() -> String {
    ["ORD", "EQ", "ST", "REP", "SYNC"]
        .iter()
        .fold(sample::ROWS.to_owned(), |text, table| {
            text.replace(
                &format!("INTO {table} "),
                &format!("INTO \"mom\".\"{table}\" "),
            )
        })
}

fn qualified(mut mapping: Value) -> Value {
    for (_, entity) in mapping["entities"].as_object_mut().unwrap() {
        entity["from"] = json!(format!("mom.{}", entity["from"].as_str().unwrap()));
    }
    mapping
}

impl Server {
    /// A new database with the sample in native column types, and an account that may only read.
    fn new(dialect: Dialect, test: &str) -> Self {
        let (variable, default) = match dialect {
            Dialect::Postgresql => (
                "MOM_TEST_POSTGRESQL",
                "Driver={PostgreSQL Unicode};Server=127.0.0.1;Port=15432;Uid=postgres;Pwd=Local-Test-0nly;",
            ),
            Dialect::SqlServer => (
                "MOM_TEST_SQL_SERVER",
                "Driver={ODBC Driver 18 for SQL Server};Server=127.0.0.1,11433;Uid=sa;Pwd=Local-Test-0nly;TrustServerCertificate=yes;",
            ),
        };
        let server = Self {
            dialect,
            admin: std::env::var(variable).unwrap_or(default.into()),
            name: format!("momt_{test}_{}", std::process::id()),
        };
        let name = &server.name;
        let main = server.main();
        execute(&main, &format!("CREATE DATABASE {name}")).unwrap();
        match dialect {
            Dialect::Postgresql => {
                execute(
                    &main,
                    &format!("CREATE ROLE {name} LOGIN PASSWORD 'Read-0nly-x'"),
                )
                .unwrap();
                server.change(&format!(
                    "CREATE SCHEMA mom; GRANT USAGE ON SCHEMA mom TO {name};
                    ALTER DEFAULT PRIVILEGES IN SCHEMA mom GRANT SELECT ON TABLES TO {name}"
                ));
                server.change(r#"
                    CREATE TABLE mom."ORD"("NO" varchar(20), "PLANT" char(5), "STS" smallint, "QTY" numeric(12,3), "DUE" timestamp, "DEL" char(1));
                    CREATE TABLE mom."EQ"("ID" text, "PLANT" char(5), "LINE" text);
                    CREATE TABLE mom."ST"("N" bigint, "PLANT" char(5), "ID" text, "CODE" varchar(4), "T0" timestamp(0), "T1" timestamp);
                    CREATE TABLE mom."REP"("ID" text, "PLANT" char(5), "T" timestamp, "KIND" char(1), "Q" numeric, "EQ" text, "ORD" text, "REV" text);
                    CREATE TABLE mom."SYNC"("PLANT" char(5), "UPTO" bigint)"#);
            }
            Dialect::SqlServer => {
                execute(
                    &main,
                    &format!("ALTER DATABASE {name} SET ALLOW_SNAPSHOT_ISOLATION ON"),
                )
                .unwrap();
                execute(
                    &main,
                    &format!(
                        "CREATE LOGIN {name} WITH PASSWORD = 'Read-0nly-x', CHECK_POLICY = OFF"
                    ),
                )
                .unwrap();
                server.change("CREATE SCHEMA mom");
                server.change(&format!(
                    "CREATE USER {name} FOR LOGIN {name}; GRANT SELECT ON SCHEMA::mom TO {name}"
                ));
                server.change("
                    CREATE TABLE mom.ORD(NO varchar(20), PLANT char(5), STS smallint, QTY decimal(12,3), DUE datetime, DEL char(1));
                    CREATE TABLE mom.EQ(ID nvarchar(20), PLANT char(5), LINE nvarchar(20));
                    CREATE TABLE mom.ST(N bigint, PLANT char(5), ID nvarchar(20), CODE varchar(4), T0 datetime2(0), T1 datetime2);
                    CREATE TABLE mom.REP(ID varchar(9), PLANT char(5), T datetime, KIND char(1), Q decimal(18,4), EQ nvarchar(20), ORD varchar(20), REV varchar(9));
                    CREATE TABLE mom.SYNC(PLANT char(5), UPTO bigint)");
            }
        }
        server.change(&rows());
        server
    }

    fn main(&self) -> Connection<'static> {
        connect(&self.admin)
    }

    fn own(&self) -> Connection<'static> {
        connect(&format!("{}Database={};", self.admin, self.name))
    }

    fn change(&self, sql: &str) {
        execute(&self.own(), sql).unwrap_or_else(|error| panic!("{error}\n{sql}"));
    }

    /// The connection string of the reading account.
    fn reader(&self) -> String {
        let kept: Vec<_> = self
            .admin
            .split(';')
            .filter(|part| {
                let part = part.to_ascii_lowercase();
                !part.is_empty() && !part.starts_with("uid=") && !part.starts_with("pwd=")
            })
            .collect();
        format!(
            "{};Database={};Uid={};Pwd=Read-0nly-x;",
            kept.join(";"),
            self.name,
            self.name
        )
    }

    fn open(&self, connection: String, limit: Duration, mapping: &Value) -> Source {
        let mapping = Mapping::parse(mapping.to_string().as_bytes()).unwrap();
        let database = Odbc::new(self.dialect, connection, limit, &mapping).unwrap();
        Source::new(mapping, Database::Odbc(database))
    }

    fn confirmed(&self, limit: Duration, mut mapping: Value) -> Source {
        let draft = self.open(self.reader(), LIMIT, &mapping);
        sample::confirm(&mut mapping, &draft);
        self.open(self.reader(), limit, &mapping)
    }

    fn sample(&self) -> Source {
        self.confirmed(LIMIT, qualified(mapping()))
    }

    /// Statements of the reading account that still run, by the server's own account of it.
    fn running(&self) -> String {
        single(
            &self.main(),
            &match self.dialect {
                Dialect::Postgresql => format!(
                    "SELECT CAST(count(*) AS text) FROM pg_stat_activity WHERE usename = '{}' AND state = 'active'",
                    self.name
                ),
                Dialect::SqlServer => format!(
                    "SELECT CAST(count(*) AS varchar(9)) FROM sys.dm_exec_requests r JOIN sys.dm_exec_sessions s ON s.session_id = r.session_id WHERE s.login_name = '{}'",
                    self.name
                ),
            },
        )
    }

    /// The server's numbers of the reading account's connections.
    fn sessions(&self) -> String {
        single(
            &self.main(),
            &match self.dialect {
                Dialect::Postgresql => format!(
                    "SELECT coalesce(string_agg(CAST(pid AS text), ',' ORDER BY pid), '') FROM pg_stat_activity WHERE usename = '{}'",
                    self.name
                ),
                Dialect::SqlServer => format!(
                    "SELECT coalesce(string_agg(CAST(session_id AS varchar(9)), ','), '') FROM sys.dm_exec_sessions WHERE login_name = '{}'",
                    self.name
                ),
            },
        )
    }

    fn cut(&self) {
        for id in self.sessions().split(',') {
            let sql = match self.dialect {
                Dialect::Postgresql => format!("SELECT pg_terminate_backend({id})"),
                Dialect::SqlServer => format!("KILL {id}"),
            };
            execute(&self.main(), &sql).unwrap();
        }
    }

    fn pick<'a>(&self, postgresql: &'a str, sql_server: &'a str) -> &'a str {
        match self.dialect {
            Dialect::Postgresql => postgresql,
            Dialect::SqlServer => sql_server,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let name = &self.name;
        let statements = match self.dialect {
            Dialect::Postgresql => vec![
                format!("DROP DATABASE {name} WITH (FORCE)"),
                format!("DROP ROLE {name}"),
            ],
            Dialect::SqlServer => vec![
                format!("ALTER DATABASE {name} SET SINGLE_USER WITH ROLLBACK IMMEDIATE"),
                format!("DROP DATABASE {name}"),
                format!("DROP LOGIN {name}"),
            ],
        };
        for sql in statements {
            if let Err(error) = execute(&self.main(), &sql) {
                eprintln!("{sql}: {error}");
            }
        }
    }
}

macro_rules! on_both {
    ($($name:ident)*) => {
        mod postgresql {
            $(#[test] fn $name() { super::$name(&super::Server::new(super::Dialect::Postgresql, stringify!($name))); })*
        }
        mod sql_server {
            $(#[test] fn $name() { super::$name(&super::Server::new(super::Dialect::SqlServer, stringify!($name))); })*
        }
    };
}

on_both! {
    hand_answers account_cannot_write long_query_is_stopped held_lock_does_not_wait_forever
    lost_connection_is_replaced structure_changes native_types odd_types_are_refused
    one_read_sees_one_state failed_login doubled_join
}

fn hand_answers(server: &Server) {
    let source = server.sample();
    sample::check_work_orders(&source);
    sample::check_states(&source);
    sample::check_output(&source);
    let read = source.read().unwrap();
    for id in ["W-1\0", "工单", "'; DROP TABLE mom.EQ; --", "w-1"] {
        assert!(read.work_orders(Some(id), 5).unwrap().0.is_empty(), "{id}");
    }
    drop(read);
    // The result does not depend on the language and date order of the login.
    let main = server.main();
    let name = &server.name;
    for sql in match server.dialect {
        Dialect::Postgresql => vec![
            format!("ALTER ROLE {name} SET datestyle = 'German, DMY'"),
            format!("ALTER ROLE {name} SET timezone = 'Asia/Shanghai'"),
        ],
        Dialect::SqlServer => vec![format!("ALTER LOGIN {name} WITH DEFAULT_LANGUAGE = German")],
    } {
        execute(&main, &sql).unwrap();
    }
    let source = server.sample();
    sample::check_work_orders(&source);
    sample::check_states(&source);
    sample::check_output(&source);
}

fn account_cannot_write(server: &Server) {
    let reader = connect(&server.reader());
    for sql in [
        "INSERT INTO \"mom\".\"EQ\" VALUES ('X','P01','L')",
        "UPDATE \"mom\".\"EQ\" SET \"LINE\" = 'X'",
        "DELETE FROM \"mom\".\"EQ\"",
        "DROP TABLE \"mom\".\"EQ\"",
        "CREATE TABLE \"mom\".\"NEW\"(a int)",
    ] {
        let Err(Error::Diagnostics { record, .. }) = execute(&reader, sql) else {
            panic!("the database accepted {sql}");
        };
        let denied = match server.dialect {
            Dialect::Postgresql => record.state.as_str() == "42501",
            // No permission on the object, to create a table, on the schema, or to drop.
            Dialect::SqlServer => [229, 262, 2760, 3701].contains(&record.native_error),
        };
        assert!(denied, "{sql}: {record}");
    }
    assert_eq!(
        server.sample().read().unwrap().equipment().unwrap().len(),
        2
    );

    let may_write = |source: &Source| {
        let session = source.database.session().unwrap();
        session.may_write(&source.mapping.entities[&EntityKind::Equipment])
    };
    assert_eq!(may_write(&server.sample()), Ok(false));
    let administrator = format!("{}Database={};", server.admin, server.name);
    let source = server.open(administrator, LIMIT, &qualified(mapping()));
    assert_eq!(may_write(&source), Ok(true));
    server.change(&format!(
        "GRANT UPDATE ON \"mom\".\"EQ\" TO {}",
        server.name
    ));
    assert_eq!(may_write(&server.sample()), Ok(true));
}

fn long_query_is_stopped(server: &Server) {
    server.change(server.pick(
        "CREATE VIEW mom.\"SLOW\" AS SELECT CAST(count(*) AS text) AS \"ID\", 'P01'::text AS \"PLANT\"
         FROM generate_series(1,100000) a, generate_series(1,100000) b WHERE a.a # b.b = 7",
        "CREATE VIEW mom.SLOW AS SELECT CAST(count_big(*) AS varchar(20)) AS ID, 'P01' AS PLANT
         FROM sys.all_columns a, sys.all_columns b, sys.all_columns c WHERE a.column_id ^ b.column_id ^ c.column_id = 7",
    ));
    let mut slow = qualified(mapping());
    slow["entities"] = json!({"equipment": {"from": "mom.SLOW", "key": "ID", "fields": {"equipment_id": {"column": "ID"}}}});
    let source = server.confirmed(Duration::from_secs(2), slow);
    let began = Instant::now();
    let error = source.read().unwrap().equipment().err();
    assert_eq!(error, Some(ReadError::TimedOut));
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        server.running(),
        "0",
        "the query still runs in the database"
    );
}

fn held_lock_does_not_wait_forever(server: &Server) {
    let source = server.confirmed(Duration::from_secs(3), qualified(mapping()));
    let writer = server.own();
    writer.set_autocommit(false).unwrap();
    // SQL Server blocks even a snapshot when the structure is locked.
    execute(&writer, "ALTER TABLE \"mom\".\"EQ\" ADD \"NOTE\" int").unwrap();
    let began = Instant::now();
    let error = source.read().and_then(|read| read.equipment()).err();
    assert_eq!(error, Some(ReadError::TimedOut));
    assert!(began.elapsed() < Duration::from_secs(6));
    writer.rollback().unwrap();
    assert_eq!(source.read().unwrap().equipment().unwrap().len(), 2);
}

fn lost_connection_is_replaced(server: &Server) {
    let source = server.sample();
    let used = |source: &Source| source.read().unwrap().equipment().unwrap().len();
    assert_eq!(used(&source), 2);
    let first = server.sessions();
    assert!(!first.is_empty() && !first.contains(','), "{first}");
    assert_eq!(used(&source), 2);
    assert_eq!(server.sessions(), first, "the connection is not kept");
    server.cut();
    assert_eq!(used(&source), 2, "a lost connection was not replaced");
    // Lost in the middle of a read: that read fails, and the next one works.
    let read = source.read().unwrap();
    server.cut();
    assert_eq!(read.equipment().err(), Some(ReadError::Unavailable));
    drop(read);
    assert_eq!(used(&source), 2);
}

fn structure_changes(server: &Server) {
    let source = server.sample();
    let equipment = || {
        source
            .read()
            .and_then(|read| read.equipment())
            .map(|list| list.len())
    };
    server.change("ALTER TABLE \"mom\".\"EQ\" ADD \"NOTE\" int");
    assert_eq!(equipment(), Ok(2), "unused columns may change");
    server.change(server.pick(
        "ALTER TABLE mom.\"EQ\" ALTER COLUMN \"LINE\" TYPE varchar(30)",
        "ALTER TABLE mom.EQ ALTER COLUMN LINE varchar(30)",
    ));
    assert_eq!(equipment(), Err(ReadError::SchemaChanged));
    assert!(
        source.read().unwrap().work_orders(None, 1).is_ok(),
        "other entities still work"
    );
    server.change("DROP TABLE \"mom\".\"EQ\"");
    assert_eq!(equipment(), Err(ReadError::SchemaChanged));
    server.change(&format!(
        "REVOKE SELECT ON \"mom\".\"ORD\" FROM {}",
        server.name
    ));
    if server.dialect == Dialect::SqlServer {
        server.change(&format!("DENY SELECT ON mom.ORD TO {}", server.name));
    }
    assert!(source.read().unwrap().work_orders(None, 1).is_err());
    assert!(source.read().unwrap().output(&window()).is_ok());
}

/// Orders and output in the types that customers use besides the ones of the sample.
fn native_types(server: &Server) {
    server.change(server.pick(
        "CREATE TYPE mom.stage AS ENUM ('进行中', '完成');
         CREATE TABLE mom.\"工单\"(id uuid, plant int, code text, status mom.stage, qty double precision, due timestamptz);
         INSERT INTO mom.\"工单\" VALUES
          ('6f9619ff-8b86-d011-b42d-00c04fc964ff', 1, ' 工单-Å1 ', '进行中', 0.1, '2026-11-01 01:30:00-08'),
          ('7f9619ff-8b86-d011-b42d-00c04fc964ff', 1, '工单-å1', '完成', 1e-7, NULL),
          ('8f9619ff-8b86-d011-b42d-00c04fc964ff', 2, 'X', '完成', 1, NULL);
         CREATE TABLE mom.\"REPORT\"(id int, plant int, at timestamptz, ok real, bad numeric(20,10));
         INSERT INTO mom.\"REPORT\" VALUES (1, 1, '2026-11-01 01:30:00-07', 1.5, 0.5), (2, 1, '2026-11-01 01:30:00-08', 2.25, 0)",
        "CREATE TABLE mom.[工单](id uniqueidentifier, plant int, code nvarchar(20) COLLATE Latin1_General_CI_AI, status nvarchar(9), qty float, due datetimeoffset);
         INSERT INTO mom.[工单] VALUES
          ('6f9619ff-8b86-d011-b42d-00c04fc964ff', 1, N' 工单-Å1 ', N'进行中', 0.1, '2026-11-01 01:30:00 -08:00'),
          ('7f9619ff-8b86-d011-b42d-00c04fc964ff', 1, N'工单-å1', N'完成', 1e-7, NULL),
          ('8f9619ff-8b86-d011-b42d-00c04fc964ff', 2, N'X', N'完成', 1, NULL);
         CREATE TABLE mom.REPORT(id tinyint, plant int, at datetimeoffset, ok real, bad money);
         INSERT INTO mom.REPORT VALUES (1, 1, '2026-11-01 01:30:00 -07:00', 1.5, 0.5), (2, 1, '2026-11-01 01:30:00 -08:00', 2.25, 0)",
    ));
    let mut native = qualified(mapping());
    native["scope"] = json!({"column": "plant", "value": 1});
    let quantity = |column: &str| json!({"column": column, "type": "decimal", "unit": "each"});
    native["entities"] = json!({
        "work_order": {"from": "mom.工单", "key": "id", "fields": {"number": {"column": "code"},
            "status": {"column": "status", "codes": {"进行中": "running", "完成": "complete"}},
            "planned_quantity": quantity("qty"), "due_at": {"column": "due", "type": "instant"}}},
        "output": {"from": "mom.REPORT", "key": "id", "fields": {"at": {"column": "at", "type": "instant"},
            "good_quantity": quantity("ok"), "scrap_quantity": quantity("bad")}},
    });
    let source = server.confirmed(LIMIT, native);
    let read = source.read().unwrap();
    let (orders, _) = read.work_orders(None, 5).unwrap();
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[0].number, "工单-Å1");
    assert_eq!(orders[0].status.value.as_deref(), Some("running"));
    assert_eq!(orders[0].planned_quantity.unwrap().to_string(), "0.1");
    assert_eq!(orders[1].planned_quantity.unwrap().to_string(), "0.0000001");
    // An instant is exact although this local time happens twice.
    let due = orders[0].due_at.known().unwrap();
    assert_eq!(due.to_rfc3339(), "2026-11-01T09:30:00+00:00");
    // Case and accents matter, whatever the collation says.
    let (found, _) = read.work_orders(Some("工单-å1"), 5).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].status.value.as_deref(), Some("complete"));

    let output = read.output(&window()).unwrap();
    let good: Vec<_> = output
        .iter()
        .map(|row| row.good.unwrap().to_string())
        .collect();
    let scrap: Vec<_> = output
        .iter()
        .map(|row| row.scrap.unwrap().to_string())
        .collect();
    assert_eq!(
        (good.join(" "), scrap.join(" ")),
        ("1.5 2.25".into(), "0.5 0".into())
    );
    let hours = output[1].at.known().unwrap() - output[0].at.known().unwrap();
    assert_eq!(hours.num_minutes(), 60);
}

fn odd_types_are_refused(server: &Server) {
    server.change(server.pick(
        "CREATE TABLE mom.\"ODD\"(id text, plant text, local timestamp, zoned timestamptz, day date, epoch text, raw bytea)",
        "CREATE TABLE mom.ODD(id varchar(9), plant varchar(9), local datetime2, zoned datetimeoffset, day date, epoch varchar(9), raw varbinary(9))",
    ));
    let zone = json!("America/Vancouver");
    let digest = |scope: Value, number: &str, due: Value| {
        let mut odd = qualified(mapping());
        odd["entities"] = json!({"work_order": {"from": "mom.ODD", "key": "id",
            "scope": {"column": "plant", "value": scope},
            "fields": {"number": {"column": number}, "due_at": due,
                "status": {"column": "id", "codes": {"1": "running"}}}}});
        server
            .open(server.reader(), LIMIT, &odd)
            .schema_digest(EntityKind::WorkOrder)
    };
    let local = |column: &str| json!({"column": column, "type": "local_datetime", "zone": zone});
    let plain = |column: &str, kind: &str| json!({"column": column, "type": kind});
    assert!(digest(json!("P"), "id", local("local")).is_ok());
    assert!(digest(json!("P"), "id", plain("zoned", "instant")).is_ok());
    let mut compact = local("local");
    compact["format"] = json!("%Y%m%d%H%M%S");
    for (scope, number, due) in [
        (json!("P"), "id", local("zoned")),
        (json!("P"), "id", plain("local", "instant")),
        (json!("P"), "id", local("day")),
        (json!("P"), "id", plain("epoch", "epoch_seconds")),
        (json!("P"), "id", compact),
        (json!("P"), "raw", local("local")),
        (json!("P\0"), "id", local("local")),
    ] {
        let result = digest(scope, number, due.clone());
        assert_eq!(result, Err(ReadError::TypeMismatch), "{number} {due}");
    }
    let unnamed = Mapping::parse(mapping().to_string().as_bytes()).unwrap();
    let refused = Odbc::new(server.dialect, server.reader(), LIMIT, &unnamed);
    assert!(
        refused.is_err(),
        "a table without a schema depends on the account"
    );
}

/// What a writer commits during a read stays out of it, when the database can promise that.
fn one_read_sees_one_state(server: &Server) {
    let source = server.sample();
    let read = source.read().unwrap();
    assert_eq!(read.equipment().unwrap().len(), 2);
    server.change("DELETE FROM \"mom\".\"EQ\" WHERE \"ID\" = 'M-2'");
    assert_eq!(read.equipment().unwrap().len(), 2);
    drop(read);
    assert_eq!(source.read().unwrap().equipment().unwrap().len(), 1);

    let consistent = |source: &Source| match source.database.session().unwrap() {
        Session::Odbc(session) => session.consistent(),
        Session::Sqlite(_) => unreachable!(),
    };
    assert!(consistent(&source));
    if server.dialect == Dialect::SqlServer {
        let sql = format!(
            "ALTER DATABASE {} SET ALLOW_SNAPSHOT_ISOLATION OFF",
            server.name
        );
        execute(&server.main(), &sql).unwrap();
        let source = server.sample();
        assert!(!consistent(&source), "the missing snapshot is not reported");
        sample::check_output(&source);
    }
}

fn failed_login(server: &Server) {
    let wrong = server.reader().replace("Read-0nly-x", "Wrong-Secret-1");
    let reader = server.reader();
    let local = match server.dialect {
        Dialect::Postgresql => "Driver={PostgreSQL Unicode};Server=127.0.0.1;Port=1;",
        Dialect::SqlServer => {
            "Driver={ODBC Driver 18 for SQL Server};Server=127.0.0.1,1;TrustServerCertificate=yes;"
        }
    };
    let closed = format!("{local}{}", &reader[reader.find("Database=").unwrap()..]);
    for connection in [wrong, closed] {
        let parsed = Mapping::parse(qualified(mapping()).to_string().as_bytes()).unwrap();
        let database = Odbc::new(server.dialect, connection, LIMIT, &parsed).unwrap();
        let began = Instant::now();
        let problem = database.connection_problem().unwrap();
        assert!(problem.starts_with("SQLSTATE "), "{problem}");
        assert!(
            !problem.contains("Secret") && !problem.contains(&server.name),
            "{problem}"
        );
        assert_eq!(database.session().err(), Some(ReadError::Unavailable));
        assert!(began.elapsed() < Duration::from_secs(20));
    }
}

fn doubled_join(server: &Server) {
    let mut wrong = qualified(mapping());
    wrong["entities"]["output"]["joins"] =
        json!([{"as": "o", "table": "mom.ORD", "on": [["ORD", "NO"]]}]);
    let result = server
        .confirmed(LIMIT, wrong.clone())
        .read()
        .unwrap()
        .output(&window());
    assert_eq!(result.err(), Some(ReadError::InvalidData));
    wrong["entities"]["output"]["joins"][0]["on"] = json!([["ORD", "NO"], ["PLANT", "PLANT"]]);
    wrong["entities"]["output"]["scope"] = json!({"column": "o.PLANT", "value": "P01"});
    let source = server.confirmed(LIMIT, wrong);
    assert_eq!(source.read().unwrap().output(&window()).unwrap().len(), 10);
}
