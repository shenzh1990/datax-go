use super::{
    ConnectionInput, Job, Run, RunStatus, Source, Store, apps, data_api, metadata, private_options,
};
use crate::access::Access;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, Row, Transaction, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

const SCHEMA_VERSION: u32 = 2;
const APP_ID: u32 = 0x44485542;

const SCHEMA: &str = "
    CREATE TABLE metadata (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        next_id INTEGER NOT NULL,
        access_next_id INTEGER NOT NULL
    );
    CREATE TABLE sources (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        jdbc_url TEXT NOT NULL,
        username TEXT NOT NULL,
        password TEXT,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE jobs (
        id INTEGER PRIMARY KEY,
        source_id INTEGER NOT NULL REFERENCES sources(id) DEFERRABLE INITIALLY DEFERRED,
        target_id INTEGER NOT NULL REFERENCES sources(id) DEFERRABLE INITIALLY DEFERRED,
        config TEXT NOT NULL,
        next_run_at TEXT,
        updated_at TEXT NOT NULL
    );
    -- Run history remains after its job has been deleted.
    CREATE TABLE runs (
        id INTEGER PRIMARY KEY,
        job_id INTEGER NOT NULL,
        job_name TEXT NOT NULL,
        status TEXT NOT NULL,
        trigger TEXT NOT NULL,
        started_at TEXT NOT NULL,
        finished_at TEXT
    );
    CREATE TABLE endpoints (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        slug TEXT UNIQUE NOT NULL,
        source_id INTEGER NOT NULL REFERENCES sources(id) DEFERRABLE INITIALLY DEFERRED,
        schema_name TEXT NOT NULL,
        object_name TEXT NOT NULL,
        columns TEXT NOT NULL,
        filters TEXT NOT NULL,
        order_by TEXT,
        descending INTEGER NOT NULL CHECK (descending IN (0, 1)),
        enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
        max_rows INTEGER NOT NULL,
        token_hash TEXT
    );
    CREATE TABLE applications (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL,
        org_id INTEGER NOT NULL REFERENCES organizations(id) DEFERRABLE INITIALLY DEFERRED,
        enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
        secret_hash TEXT NOT NULL
    );
    CREATE TABLE application_endpoints (
        application_id INTEGER NOT NULL REFERENCES applications(id) DEFERRABLE INITIALLY DEFERRED,
        endpoint_id INTEGER NOT NULL REFERENCES endpoints(id) DEFERRABLE INITIALLY DEFERRED,
        position INTEGER NOT NULL,
        PRIMARY KEY (application_id, endpoint_id),
        UNIQUE (application_id, position)
    );";

const METADATA_SCHEMA: &str = "
    -- Origin is a snapshot and remains meaningful after its source is deleted.
    CREATE TABLE metadata_standards (
        id INTEGER PRIMARY KEY,
        code TEXT NOT NULL UNIQUE COLLATE NOCASE,
        name TEXT NOT NULL,
        description TEXT NOT NULL,
        source_id INTEGER,
        source_name TEXT,
        schema_name TEXT,
        object_name TEXT,
        object_kind TEXT,
        updated_at TEXT NOT NULL,
        CHECK (
            (source_id IS NULL AND source_name IS NULL AND schema_name IS NULL AND
                object_name IS NULL AND object_kind IS NULL) OR
            (source_id IS NOT NULL AND source_name IS NOT NULL AND schema_name IS NOT NULL AND
                object_name IS NOT NULL AND object_kind IS NOT NULL)
        )
    );
    CREATE TABLE metadata_fields (
        standard_id INTEGER NOT NULL REFERENCES metadata_standards(id) ON DELETE CASCADE,
        position INTEGER NOT NULL CHECK (position >= 0),
        name TEXT NOT NULL,
        data_type TEXT NOT NULL,
        nullable INTEGER NOT NULL CHECK (nullable IN (0, 1)),
        description TEXT NOT NULL,
        PRIMARY KEY (standard_id, position),
        UNIQUE (standard_id, name)
    );
    CREATE TABLE metadata_mappings (
        id INTEGER PRIMARY KEY,
        standard_id INTEGER NOT NULL REFERENCES metadata_standards(id) DEFERRABLE INITIALLY DEFERRED,
        source_id INTEGER NOT NULL REFERENCES sources(id) DEFERRABLE INITIALLY DEFERRED,
        source_name TEXT NOT NULL,
        schema_name TEXT NOT NULL,
        object_name TEXT NOT NULL,
        object_kind TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        UNIQUE (source_id, schema_name, object_name)
    );
    CREATE TABLE metadata_mapping_fields (
        mapping_id INTEGER NOT NULL REFERENCES metadata_mappings(id) ON DELETE CASCADE,
        position INTEGER NOT NULL CHECK (position >= 0),
        source_field TEXT NOT NULL,
        standard_field TEXT NOT NULL,
        PRIMARY KEY (mapping_id, position),
        UNIQUE (mapping_id, source_field),
        UNIQUE (mapping_id, standard_field)
    );";

pub(super) struct StoreDb(Connection);

impl StoreDb {
    pub(super) fn open(directory: &Path) -> Result<(Self, Store)> {
        Self::open_inner(directory).context("无法加载数据中台 SQLite 状态")
    }

    fn open_inner(directory: &Path) -> Result<(Self, Store)> {
        let directory = directory.canonicalize()?;
        let path = directory.join("state.sqlite3");
        // SQLite derives journal permissions from the already-private database file.
        if !private_file_exists(&path)? {
            private_options(&path, OpenOptions::new().write(true).create_new(true))?;
        }
        let mut db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(1))?;
        db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let app_id: u32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let mut store = match (app_id, version) {
            (APP_ID, SCHEMA_VERSION) => load_store(&tx)?,
            (APP_ID, 1) => {
                tx.execute_batch(METADATA_SCHEMA)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                load_store(&tx)?
            }
            (0, 0) => {
                let objects: u64 =
                    tx.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))?;
                ensure!(objects == 0, "SQLite 文件已有未知表，无法导入旧版状态");
                let store = read_legacy(&directory)?;
                Access::create_tables(&tx)?;
                tx.execute_batch(SCHEMA)?;
                tx.execute_batch(METADATA_SCHEMA)?;
                write_store(&tx, &store, None, None)?;
                tx.pragma_update(None, "application_id", APP_ID)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                store
            }
            _ => anyhow::bail!("SQLite 文件标识或版本不受支持"),
        };
        let now = Utc::now();
        tx.execute(
            "UPDATE runs SET status = 'failed', finished_at = ?1 WHERE status = 'running'",
            [now.to_rfc3339()],
        )?;
        for run in &mut store.runs {
            if run.status == RunStatus::Running {
                run.status = RunStatus::Failed;
                run.finished_at = Some(now);
            }
        }
        tx.commit()?;
        Ok((Self(db), store))
    }

    pub(super) fn save(
        &mut self,
        store: &Store,
        old: &Store,
        dirty_run: Option<u64>,
    ) -> Result<()> {
        let tx = self.0.transaction()?;
        write_store(&tx, store, Some(old), dirty_run)?;
        tx.commit().context("无法提交数据中台 SQLite 事务")
    }

    pub(super) fn save_run(&self, store: &Store, id: u64) -> Result<()> {
        let run = store
            .runs
            .iter()
            .find(|run| run.id == id)
            .context("执行记录不存在")?;
        let updated = self.0.execute(
            "UPDATE runs SET status = ?2, finished_at = ?3 WHERE id = ?1",
            params![
                id,
                run_status(run.status),
                run.finished_at.map(|time| time.to_rfc3339())
            ],
        )?;
        ensure!(updated == 1, "SQLite 执行记录不存在");
        Ok(())
    }
}

fn private_file_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "{} 必须是普通文件", path.display());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    metadata.permissions().mode() & 0o077 == 0,
                    "{} 必须仅允许文件所有者访问",
                    path.display()
                );
            }
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn read_legacy(directory: &Path) -> Result<Store> {
    let path = directory.join("state.json");
    if !private_file_exists(&path)? {
        return Ok(Store::default());
    }
    serde_json::from_reader(File::open(&path)?).context("无法导入旧版 state.json")
}

fn rows<T>(
    db: &Connection,
    sql: &str,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = db.prepare(sql)?;
    Ok(statement
        .query_map([], read)?
        .collect::<rusqlite::Result<_>>()?)
}

fn decode(index: usize, error: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
}

fn read_json<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(index)?.as_str()?).map_err(|error| decode(index, error))
}

fn read_time(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<DateTime<Utc>>> {
    row.get::<_, Option<String>>(index)?
        .map(|value| {
            DateTime::parse_from_rfc3339(&value)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|error| decode(index, error))
        })
        .transpose()
}

fn required_time(row: &Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    read_time(row, index)?.ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(index, "timestamp".to_owned(), Type::Null)
    })
}

fn read_enum<T: DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let value = serde_json::Value::String(row.get(index)?);
    serde_json::from_value(value).map_err(|error| decode(index, error))
}

fn load_store(db: &Connection) -> Result<Store> {
    let (next_id, access_next_id) = db.query_row(
        "SELECT next_id, access_next_id FROM metadata WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let sources = rows(
        db,
        "SELECT id, name, kind, jdbc_url, username, password, updated_at FROM sources ORDER BY id",
        |row| {
            Ok(Source {
                id: row.get(0)?,
                connection: ConnectionInput {
                    name: row.get(1)?,
                    kind: row.get(2)?,
                    jdbc_url: row.get(3)?,
                    username: row.get(4)?,
                    password: row.get(5)?,
                },
                updated_at: required_time(row, 6)?,
            })
        },
    )?;
    let jobs = rows(
        db,
        "SELECT id, config, next_run_at, updated_at FROM jobs ORDER BY id",
        |row| {
            Ok(Job {
                id: row.get(0)?,
                config: read_json(row, 1)?,
                next_run_at: read_time(row, 2)?,
                updated_at: required_time(row, 3)?,
            })
        },
    )?;
    let runs = rows(
        db,
        "SELECT id, job_id, job_name, status, trigger, started_at, finished_at FROM runs ORDER BY id",
        |row| {
            Ok(Run {
                id: row.get(0)?,
                job_id: row.get(1)?,
                job_name: row.get(2)?,
                status: read_enum(row, 3)?,
                trigger: read_enum(row, 4)?,
                started_at: required_time(row, 5)?,
                finished_at: read_time(row, 6)?,
            })
        },
    )?;
    let endpoints = rows(
        db,
        "SELECT id, name, slug, source_id, schema_name, object_name, columns, filters, order_by,
                descending, enabled, max_rows, token_hash FROM endpoints ORDER BY id",
        |row| {
            Ok(data_api::Endpoint {
                id: row.get(0)?,
                definition: data_api::Definition {
                    name: row.get(1)?,
                    slug: row.get(2)?,
                    source_id: row.get(3)?,
                    schema: row.get(4)?,
                    object: row.get(5)?,
                    columns: read_json(row, 6)?,
                    filters: read_json(row, 7)?,
                    order_by: row.get(8)?,
                    descending: row.get(9)?,
                    enabled: row.get(10)?,
                    max_rows: row.get(11)?,
                },
                token_hash: row.get(12)?,
            })
        },
    )?;
    let links: Vec<(u64, u64)> = rows(
        db,
        "SELECT application_id, endpoint_id FROM application_endpoints ORDER BY application_id, position",
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut grants: HashMap<u64, Vec<u64>> = HashMap::new();
    for (id, endpoint) in links {
        grants.entry(id).or_default().push(endpoint);
    }
    let applications = rows(
        db,
        "SELECT id, name, description, org_id, enabled, secret_hash FROM applications ORDER BY id",
        |row| {
            let id = row.get(0)?;
            Ok(apps::Application {
                id,
                definition: apps::Definition {
                    name: row.get(1)?,
                    description: row.get(2)?,
                    org_id: row.get(3)?,
                    enabled: row.get(4)?,
                    endpoint_ids: grants.remove(&id).unwrap_or_default(),
                },
                secret_hash: row.get(5)?,
            })
        },
    )?;
    Ok(Store {
        next_id,
        sources,
        jobs,
        runs,
        endpoints,
        applications,
        standards: load_standards(db)?,
        metadata_mappings: load_mappings(db)?,
        access: Access::load(db, access_next_id)?,
    })
}

fn load_mappings(db: &Connection) -> Result<Vec<metadata::Mapping>> {
    let links = rows(
        db,
        "SELECT mapping_id, source_field, standard_field
         FROM metadata_mapping_fields ORDER BY mapping_id, position",
        |row| {
            Ok((
                row.get::<_, u64>(0)?,
                metadata::FieldMapping {
                    source_field: row.get(1)?,
                    standard_field: row.get(2)?,
                },
            ))
        },
    )?;
    let mut fields: HashMap<u64, Vec<metadata::FieldMapping>> = HashMap::new();
    for (id, field) in links {
        fields.entry(id).or_default().push(field);
    }
    rows(
        db,
        "SELECT id, standard_id, source_id, source_name, schema_name, object_name, object_kind,
             updated_at FROM metadata_mappings ORDER BY id",
        |row| {
            let id = row.get(0)?;
            Ok(metadata::Mapping {
                id,
                standard_id: row.get(1)?,
                origin: metadata::Origin {
                    source_id: row.get(2)?,
                    source_name: row.get(3)?,
                    schema: row.get(4)?,
                    object: row.get(5)?,
                    kind: row.get(6)?,
                },
                fields: fields.remove(&id).unwrap_or_default(),
                updated_at: required_time(row, 7)?,
            })
        },
    )
}

fn load_standards(db: &Connection) -> Result<Vec<metadata::Standard>> {
    let links = rows(
        db,
        "SELECT standard_id, name, data_type, nullable, description
         FROM metadata_fields ORDER BY standard_id, position",
        |row| {
            Ok((
                row.get::<_, u64>(0)?,
                metadata::Field {
                    name: row.get(1)?,
                    data_type: row.get(2)?,
                    nullable: row.get(3)?,
                    description: row.get(4)?,
                },
            ))
        },
    )?;
    let mut fields: HashMap<u64, Vec<metadata::Field>> = HashMap::new();
    for (id, field) in links {
        fields.entry(id).or_default().push(field);
    }
    rows(
        db,
        "SELECT id, code, name, description, source_id, source_name, schema_name, object_name,
             object_kind, updated_at FROM metadata_standards ORDER BY id",
        |row| {
            let id = row.get(0)?;
            let origin = match row.get::<_, Option<u64>>(4)? {
                Some(source_id) => Some(metadata::Origin {
                    source_id,
                    source_name: row.get(5)?,
                    schema: row.get(6)?,
                    object: row.get(7)?,
                    kind: row.get(8)?,
                }),
                None => None,
            };
            Ok(metadata::Standard {
                id,
                code: row.get(1)?,
                name: row.get(2)?,
                description: row.get(3)?,
                origin,
                fields: fields.remove(&id).unwrap_or_default(),
                updated_at: required_time(row, 9)?,
            })
        },
    )
}

fn sync_rows<T: PartialEq>(
    current: &[T],
    previous: Option<&[T]>,
    id: impl Fn(&T) -> u64,
    mut save: impl FnMut(&T) -> Result<()>,
    mut remove: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    let previous = previous.unwrap_or_default();
    if current == previous {
        return Ok(());
    }
    let mut deleted = previous
        .iter()
        .map(|value| (id(value), value))
        .collect::<HashMap<_, _>>();
    for value in current {
        if deleted.remove(&id(value)) != Some(value) {
            save(value)?;
        }
    }
    for id in deleted.into_keys() {
        remove(id)?;
    }
    Ok(())
}

fn run_status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Success => "success",
        RunStatus::Failed => "failed",
        RunStatus::Stopped => "stopped",
    }
}

fn save_runs(
    db: &Transaction<'_>,
    now: &Store,
    old: Option<&Store>,
    dirty_run: Option<u64>,
) -> Result<()> {
    let before = old.map_or(0, |store| store.runs.len());
    ensure!(now.runs.len() >= before, "执行历史不能缩短");
    let mut statement = db.prepare_cached(
        "INSERT INTO runs (id, job_id, job_name, status, trigger, started_at, finished_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET status=excluded.status, finished_at=excluded.finished_at",
    )?;
    let dirty = dirty_run.and_then(|id| now.runs.iter().find(|run| run.id == id));
    for run in dirty.into_iter().chain(&now.runs[before..]) {
        let trigger = match run.trigger {
            super::Trigger::Manual => "manual",
            super::Trigger::Scheduled => "scheduled",
        };
        statement.execute(params![
            run.id,
            run.job_id,
            run.job_name,
            run_status(run.status),
            trigger,
            run.started_at.to_rfc3339(),
            run.finished_at.map(|time| time.to_rfc3339()),
        ])?;
    }
    Ok(())
}

fn save_standards(db: &Transaction<'_>, now: &Store, old: Option<&Store>) -> Result<()> {
    sync_rows(
        &now.standards,
        old.map(|store| store.standards.as_slice()),
        |standard| standard.id,
        |standard| {
            let origin = standard.origin.as_ref();
            db.prepare_cached(
                "INSERT INTO metadata_standards (id, code, name, description, source_id,
                     source_name, schema_name, object_name, object_kind, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET code=excluded.code, name=excluded.name,
                     description=excluded.description, source_id=excluded.source_id,
                     source_name=excluded.source_name, schema_name=excluded.schema_name,
                     object_name=excluded.object_name, object_kind=excluded.object_kind,
                     updated_at=excluded.updated_at",
            )?
            .execute(params![
                standard.id,
                standard.code,
                standard.name,
                standard.description,
                origin.map(|item| item.source_id),
                origin.map(|item| item.source_name.as_str()),
                origin.map(|item| item.schema.as_str()),
                origin.map(|item| item.object.as_str()),
                origin.map(|item| item.kind.as_str()),
                standard.updated_at.to_rfc3339(),
            ])?;
            db.execute(
                "DELETE FROM metadata_fields WHERE standard_id = ?1",
                [standard.id],
            )?;
            let mut insert = db.prepare_cached(
                "INSERT INTO metadata_fields (standard_id, position, name, data_type, nullable, description)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (position, field) in standard.fields.iter().enumerate() {
                insert.execute(params![
                    standard.id,
                    position,
                    field.name,
                    field.data_type,
                    field.nullable,
                    field.description,
                ])?;
            }
            Ok(())
        },
        |id| {
            db.execute("DELETE FROM metadata_standards WHERE id = ?1", [id])?;
            Ok(())
        },
    )
}

fn save_mappings(db: &Transaction<'_>, now: &Store, old: Option<&Store>) -> Result<()> {
    sync_rows(
        &now.metadata_mappings,
        old.map(|store| store.metadata_mappings.as_slice()),
        |mapping| mapping.id,
        |mapping| {
            let origin = &mapping.origin;
            db.prepare_cached(
                "INSERT INTO metadata_mappings (id, standard_id, source_id, source_name,
                     schema_name, object_name, object_kind, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET standard_id=excluded.standard_id,
                     source_id=excluded.source_id, source_name=excluded.source_name,
                     schema_name=excluded.schema_name, object_name=excluded.object_name,
                     object_kind=excluded.object_kind, updated_at=excluded.updated_at",
            )?
            .execute(params![
                mapping.id,
                mapping.standard_id,
                origin.source_id,
                origin.source_name,
                origin.schema,
                origin.object,
                origin.kind,
                mapping.updated_at.to_rfc3339(),
            ])?;
            db.execute(
                "DELETE FROM metadata_mapping_fields WHERE mapping_id = ?1",
                [mapping.id],
            )?;
            let mut insert = db.prepare_cached(
                "INSERT INTO metadata_mapping_fields (mapping_id, position, source_field, standard_field)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (position, field) in mapping.fields.iter().enumerate() {
                insert.execute(params![
                    mapping.id,
                    position,
                    field.source_field,
                    field.standard_field,
                ])?;
            }
            Ok(())
        },
        |id| {
            db.execute("DELETE FROM metadata_mappings WHERE id = ?1", [id])?;
            Ok(())
        },
    )
}

fn write_store(
    db: &Transaction<'_>,
    now: &Store,
    old: Option<&Store>,
    dirty_run: Option<u64>,
) -> Result<()> {
    now.access.save(db, old.map(|store| &store.access))?;
    save_standards(db, now, old)?;
    save_mappings(db, now, old)?;
    sync_rows(
        &now.sources,
        old.map(|store| store.sources.as_slice()),
        |source| source.id,
        |source| {
            let data = &source.connection;
            db.prepare_cached(
            "INSERT INTO sources (id, name, kind, jdbc_url, username, password, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, kind=excluded.kind, jdbc_url=excluded.jdbc_url,
                username=excluded.username, password=excluded.password, updated_at=excluded.updated_at",
        )?.execute(params![source.id, data.name, data.kind, data.jdbc_url, data.username, data.password,
            source.updated_at.to_rfc3339()])?;
            Ok(())
        },
        |id| {
            db.execute("DELETE FROM sources WHERE id = ?1", [id])?;
            Ok(())
        },
    )?;
    sync_rows(
        &now.jobs,
        old.map(|store| store.jobs.as_slice()),
        |job| job.id,
        |job| {
            db.prepare_cached(
            "INSERT INTO jobs (id, source_id, target_id, config, next_run_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET source_id=excluded.source_id, target_id=excluded.target_id,
               config=excluded.config, next_run_at=excluded.next_run_at, updated_at=excluded.updated_at",
        )?.execute(params![job.id, job.config.source_id, job.config.target_id, serde_json::to_string(&job.config)?,
            job.next_run_at.map(|time| time.to_rfc3339()), job.updated_at.to_rfc3339()])?;
            Ok(())
        },
        |id| {
            db.execute("DELETE FROM jobs WHERE id = ?1", [id])?;
            Ok(())
        },
    )?;
    save_runs(db, now, old, dirty_run)?;
    sync_rows(
        &now.endpoints,
        old.map(|store| store.endpoints.as_slice()),
        |endpoint| endpoint.id,
        |endpoint| {
            let d = &endpoint.definition;
            db.prepare_cached(
            "INSERT INTO endpoints (id, name, slug, source_id, schema_name, object_name, columns, filters,
                 order_by, descending, enabled, max_rows, token_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, slug=excluded.slug, source_id=excluded.source_id,
                 schema_name=excluded.schema_name, object_name=excluded.object_name, columns=excluded.columns,
                 filters=excluded.filters, order_by=excluded.order_by, descending=excluded.descending,
                 enabled=excluded.enabled, max_rows=excluded.max_rows, token_hash=excluded.token_hash",
        )?.execute(params![endpoint.id, d.name, d.slug, d.source_id, d.schema, d.object,
            serde_json::to_string(&d.columns)?, serde_json::to_string(&d.filters)?, d.order_by, d.descending, d.enabled,
            d.max_rows, endpoint.token_hash])?;
            Ok(())
        },
        |id| {
            db.execute("DELETE FROM endpoints WHERE id = ?1", [id])?;
            Ok(())
        },
    )?;
    sync_rows(
        &now.applications,
        old.map(|store| store.applications.as_slice()),
        |app| app.id,
        |app| {
            let d = &app.definition;
            db.prepare_cached(
                "INSERT INTO applications (id, name, description, org_id, enabled, secret_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, description=excluded.description,
                org_id=excluded.org_id, enabled=excluded.enabled, secret_hash=excluded.secret_hash",
            )?
            .execute(params![
                app.id,
                d.name,
                d.description,
                d.org_id,
                d.enabled,
                app.secret_hash
            ])?;
            db.execute(
                "DELETE FROM application_endpoints WHERE application_id = ?1",
                [app.id],
            )?;
            let mut grant = db.prepare_cached(
            "INSERT INTO application_endpoints (application_id, endpoint_id, position) VALUES (?1, ?2, ?3)",
        )?;
            for (position, endpoint) in d.endpoint_ids.iter().enumerate() {
                grant.execute(params![app.id, endpoint, position])?;
            }
            Ok(())
        },
        |id| {
            db.execute(
                "DELETE FROM application_endpoints WHERE application_id = ?1",
                [id],
            )?;
            db.execute("DELETE FROM applications WHERE id = ?1", [id])?;
            Ok(())
        },
    )?;
    let counters = (now.next_id, now.access.next_id());
    if old.is_none_or(|store| (store.next_id, store.access.next_id()) != counters) {
        db.execute(
            "INSERT INTO metadata (id, next_id, access_next_id) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET next_id=excluded.next_id, access_next_id=excluded.access_next_id",
            params![counters.0, counters.1],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_v1_upgrade_preserves_state_and_round_trips_metadata() -> Result<()> {
        let directory = std::env::temp_dir().join(format!(
            "datax-metadata-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir(&directory)?;
        let result = (|| {
            let path = directory.join("state.sqlite3");
            private_options(&path, OpenOptions::new().write(true).create_new(true))?;
            {
                let db = Connection::open(&path)?;
                Access::create_tables(&db)?;
                db.execute_batch(SCHEMA)?;
                db.execute("INSERT INTO metadata VALUES (1, 10, 1)", [])?;
                db.pragma_update(None, "application_id", APP_ID)?;
                db.pragma_update(None, "user_version", 1)?;
            }

            let (mut db, previous) = StoreDb::open(&directory)?;
            assert_eq!(previous.next_id, 10);
            assert!(previous.standards.is_empty());
            assert!(previous.metadata_mappings.is_empty());
            let version: u32 =
                db.0.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, SCHEMA_VERSION);

            let mut changed = previous.clone();
            let standard = metadata::Standard {
                id: changed.new_id(),
                code: "catalog.sample".into(),
                name: "标准".into(),
                description: "来源已移除".into(),
                origin: Some(metadata::Origin {
                    source_id: 99,
                    source_name: "旧数据源".into(),
                    schema: "public".into(),
                    object: "example".into(),
                    kind: "view".into(),
                }),
                fields: ["z", "Z", "a"]
                    .into_iter()
                    .map(|name| metadata::Field {
                        name: name.into(),
                        data_type: "integer".into(),
                        nullable: true,
                        description: String::new(),
                    })
                    .collect(),
                updated_at: Utc::now(),
            };
            let source_id = changed.new_id();
            changed.sources.push(Source {
                id: source_id,
                connection: ConnectionInput {
                    name: "当前数据源".into(),
                    kind: "postgresql".into(),
                    jdbc_url: "jdbc:postgresql://localhost/source".into(),
                    username: "source".into(),
                    password: None,
                },
                updated_at: Utc::now(),
            });
            let mut mapping_origin = standard.origin.clone().unwrap();
            mapping_origin.source_id = source_id;
            mapping_origin.source_name = "当前数据源".into();
            let id = changed.new_id();
            changed.metadata_mappings.push(metadata::Mapping {
                id,
                standard_id: standard.id,
                origin: mapping_origin,
                fields: [("amount_b", "Z"), ("amount_a", "a")]
                    .into_iter()
                    .map(|(source, target)| metadata::FieldMapping {
                        source_field: source.into(),
                        standard_field: target.into(),
                    })
                    .collect(),
                updated_at: Utc::now(),
            });
            changed.standards.push(standard);
            db.save(&changed, &previous, None)?;
            drop(db);

            let (mut db, reloaded) = StoreDb::open(&directory)?;
            assert_eq!(reloaded.next_id, changed.next_id);
            assert!(reloaded.standards == changed.standards);
            assert!(reloaded.metadata_mappings == changed.metadata_mappings);
            changed.sources.clear();
            assert!(db.save(&changed, &reloaded, None).is_err());
            changed.sources.clone_from(&reloaded.sources);
            changed.standards.clear();
            assert!(db.save(&changed, &reloaded, None).is_err());
            changed.metadata_mappings.clear();
            db.save(&changed, &reloaded, None)?;
            let fields: u64 =
                db.0.query_row("SELECT COUNT(*) FROM metadata_fields", [], |row| row.get(0))?;
            assert_eq!(fields, 0);
            let pairs: u64 =
                db.0.query_row("SELECT COUNT(*) FROM metadata_mapping_fields", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(pairs, 0);
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }
}
