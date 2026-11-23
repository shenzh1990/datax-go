// DataX-compatible data sync tool for MySQL, PostgreSQL, and Oracle
// Mirrors DataX job JSON structure, channel-based flow control, and statistics

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod access;
mod db;
mod record;
mod split;
mod transform;
mod web;
mod web_meta;
mod web_run;

use db::{Conn, DbKind};
use record::Record;

// Simple timestamped logging
macro_rules! log {
    ($($arg:tt)*) => {{
        let now = chrono::Local::now();
        eprintln!("[{}] {}", now.format("%Y-%m-%d %H:%M:%S"), format!($($arg)*));
    }};
}

// Global stats tracking
struct Stats {
    read_records: AtomicU64,
    read_bytes: AtomicU64,
    write_records: AtomicU64,
    write_bytes: AtomicU64,
    dirty_records: AtomicU64,
    filtered_records: AtomicU64,
    tasks_total: usize,
    tasks_done: AtomicU64,
    start: Instant,
}

impl Stats {
    fn new(tasks: usize) -> Self {
        Stats {
            read_records: AtomicU64::new(0),
            read_bytes: AtomicU64::new(0),
            write_records: AtomicU64::new(0),
            write_bytes: AtomicU64::new(0),
            dirty_records: AtomicU64::new(0),
            filtered_records: AtomicU64::new(0),
            tasks_total: tasks,
            tasks_done: AtomicU64::new(0),
            start: Instant::now(),
        }
    }

    fn add_read(&self, records: u64, bytes: u64) {
        self.read_records.fetch_add(records, Ordering::Relaxed);
        self.read_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn add_write(&self, records: u64, bytes: u64) {
        self.write_records.fetch_add(records, Ordering::Relaxed);
        self.write_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn add_filtered(&self, count: u64) {
        self.filtered_records.fetch_add(count, Ordering::Relaxed);
    }

    fn task_done(&self) {
        self.tasks_done.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> (u64, u64, u64, u64, u64, u64, f64) {
        let r_rec = self.read_records.load(Ordering::Relaxed);
        let r_bytes = self.read_bytes.load(Ordering::Relaxed);
        let w_rec = self.write_records.load(Ordering::Relaxed);
        let w_bytes = self.write_bytes.load(Ordering::Relaxed);
        let dirty = self.dirty_records.load(Ordering::Relaxed);
        let filtered = self.filtered_records.load(Ordering::Relaxed);
        let done = self.tasks_done.load(Ordering::Relaxed);
        let pct = (done as f64 / self.tasks_total as f64) * 100.0;
        (r_rec, r_bytes, w_rec, w_bytes, dirty, filtered, pct)
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("serve") => {
            let mut port = 8787;
            let mut directory = std::path::PathBuf::from(".datax-web");
            let mut options = args[2..].iter();
            while let Some(option) = options.next() {
                match option.as_str() {
                    "--port" => port = options.next().context("Missing --port value")?.parse()?,
                    "--data-dir" => {
                        directory = options.next().context("Missing --data-dir value")?.into();
                    }
                    "-h" | "--help" => {
                        println!("Usage: datax serve [--port 8787] [--data-dir .datax-web]");
                        return Ok(());
                    }
                    _ => bail!("Unknown serve option: {option}"),
                }
            }
            return web::serve(port, &directory);
        }
        Some("__web-job") => return web_run::child_job(),
        Some("__web-test-source") => return web_run::child_test_source(),
        _ => {}
    }

    if args.len() < 2 {
        eprintln!("Usage: datax <job.json> [-p \"-Dkey=value ...\"]");
        eprintln!("       datax serve [--port 8787] [--data-dir .datax-web]");
        std::process::exit(1);
    }

    let job_path = &args[1];
    let mut params = HashMap::new();

    // Parse -p parameters for ${var} substitution
    if args.len() > 2 && args[2] == "-p" && args.len() > 3 {
        for pair in args[3].split_whitespace() {
            if let Some(kv) = pair.strip_prefix("-D") {
                if let Some((k, v)) = kv.split_once('=') {
                    params.insert(k.to_string(), v.to_string());
                }
            }
        }
    }

    let job_text = std::fs::read_to_string(job_path)
        .with_context(|| format!("Failed to read job file: {}", job_path))?;

    // Substitute parameters
    let mut job_text = job_text;
    for (k, v) in &params {
        job_text = job_text.replace(&format!("${{{}}}", k), v);
    }

    let job: serde_json::Value =
        serde_json::from_str(&job_text).context("Failed to parse job JSON")?;

    run_job(job)
}

fn run_job(job: Value) -> Result<()> {
    let content = job["job"]["content"]
        .as_array()
        .context("job.content must be an array")?;
    ensure!(
        content.len() == 1,
        "job.content must have exactly 1 element"
    );
    let content = &content[0];
    let settings = &job["job"]["setting"];
    let limits = ErrorLimit::new(&settings["errorLimit"])?;
    let speed = &settings["speed"];
    let channels = usize::try_from(speed["channel"].as_u64().unwrap_or(1).max(1))?;
    let pacer = Pacer::new(speed);
    let reader = &content["reader"];
    let writer = &content["writer"];
    let reader_kind = plugin_kind(reader, "reader")?;
    let writer_kind = plugin_kind(writer, "writer")?;
    let transforms = &content["transformer"];
    let writer_columns: Vec<String> = strings(&writer["parameter"]["column"], "writer columns")?
        .into_iter()
        .map(str::to_owned)
        .collect();
    let targets = writer_targets(writer_kind, writer)?;
    let pre_sql = optional_strings(&writer["parameter"]["preSql"], "writer preSql")?;
    let post_sql = optional_strings(&writer["parameter"]["postSql"], "writer postSql")?;
    let (readers, source_count) = reader_tasks(reader_kind, reader, channels)?;
    let destination_ids = target_ids(&readers, source_count, targets.len())?;
    let channels = channels.min(readers.len());
    log!("使用通道数: {}，任务数: {}", channels, readers.len());
    let stats = Stats::new(readers.len());
    let abort = AtomicBool::new(false);

    for target in &targets {
        if !pre_sql.is_empty() {
            let mut conn = db::connect(writer_kind, &target.cfg)?;
            execute_hooks(&mut *conn, &pre_sql, Some(&target.table))?;
            *target.connection.lock().unwrap() = Some(conn);
        }
    }

    let pending = Mutex::new(readers.into_iter().zip(destination_ids).enumerate());
    let transfer = Transfer {
        stats: &stats,
        abort: &abort,
        pacer: pacer.as_ref(),
        limits,
        transforms,
        columns: &writer_columns,
    };
    let finished = AtomicBool::new(false);
    let result =
        thread::scope(|scope| {
            let reporter = scope.spawn(|| {
            while !finished.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_secs(10));
                if !finished.load(Ordering::Acquire) {
                    let (read, bytes, written, _, dirty, filtered, progress) = stats.snapshot();
                    log!(
                        "读取 {} 条，{} MB | 写入 {} 条 | 脏数据 {} 条 | 过滤 {} 条 | 进度 {:.1}%",
                        read, bytes / 1024 / 1024, written, dirty, filtered, progress
                    );
                }
            }
        });
            let worker = || -> Result<()> {
                while !abort.load(Ordering::Relaxed) {
                    let Some((id, (reader, target))) = pending.lock().unwrap().next() else {
                        break;
                    };
                    match transfer.run(reader_kind, reader, writer_kind, &targets[target]) {
                        Ok(true) => {
                            stats.task_done();
                            log!("任务 {} 完成", id);
                        }
                        Ok(false) => break,
                        Err(error) => {
                            abort.store(true, Ordering::Relaxed);
                            return Err(error.context(format!("任务 {id} 失败")));
                        }
                    }
                }
                Ok(())
            };
            let mut workers = Vec::new();
            let mut result = Ok(());
            for _ in 0..channels {
                match thread::Builder::new().spawn_scoped(scope, worker) {
                    Ok(worker) => workers.push(worker),
                    Err(error) => {
                        abort.store(true, Ordering::Relaxed);
                        result = Err(error).context("无法创建任务线程");
                        break;
                    }
                }
            }
            for worker in workers {
                let outcome = match worker.join() {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        abort.store(true, Ordering::Relaxed);
                        Err(anyhow::anyhow!("任务线程异常退出"))
                    }
                };
                if result.is_ok() {
                    result = outcome;
                }
            }
            finished.store(true, Ordering::Release);
            reporter.thread().unpark();
            result
        });

    let (read, bytes, written, _, dirty, filtered, _) = stats.snapshot();
    let elapsed = stats.start.elapsed().as_secs_f64();
    log!(
        "任务总计耗时 {:.2}s | 读取 {} 条 | 写入 {} 条 | 脏数据 {} 条 | 过滤 {} 条 | 平均流量 {:.2} MB/s",
        elapsed,
        read,
        written,
        dirty,
        filtered,
        bytes as f64 / elapsed / 1024.0 / 1024.0
    );
    result?;
    limits.check(read, dirty)?;

    for target in &targets {
        if !post_sql.is_empty() {
            let mut conn = target.take_connection(writer_kind)?;
            execute_hooks(&mut *conn, &post_sql, Some(&target.table))?;
        }
    }
    Ok(())
}

fn plugin_kind(cfg: &Value, role: &str) -> Result<DbKind> {
    let name = cfg["name"]
        .as_str()
        .with_context(|| format!("Missing {role} name"))?;
    match name.strip_suffix(role) {
        Some("mysql") => Ok(DbKind::MySQL),
        Some("postgresql") => Ok(DbKind::Postgres),
        Some("oracle") => Ok(DbKind::Oracle),
        _ => bail!("Unsupported {role}: {name}"),
    }
}

fn strings<'a>(value: &'a Value, field: &str) -> Result<Vec<&'a str>> {
    let list = value
        .as_array()
        .with_context(|| format!("{field} must be an array"))?;
    ensure!(!list.is_empty(), "{field} must not be empty");
    list.iter()
        .map(|item| {
            item.as_str()
                .filter(|s| !s.trim().is_empty())
                .with_context(|| format!("Invalid string in {field}"))
        })
        .collect()
}

fn optional_strings<'a>(value: &'a Value, field: &str) -> Result<Vec<&'a str>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let list = value
        .as_array()
        .with_context(|| format!("{field} must be an array"))?;
    list.iter()
        .map(|item| {
            item.as_str()
                .with_context(|| format!("Invalid string in {field}"))
        })
        .filter(|item| !matches!(item, Ok(value) if value.trim().is_empty()))
        .collect()
}

fn connections(cfg: &Value) -> Result<&[Value]> {
    let connections = cfg["parameter"]["connection"]
        .as_array()
        .context("Missing connection array")?;
    ensure!(!connections.is_empty(), "Missing connections");
    Ok(connections)
}

fn for_connection(cfg: &Value, connection: &Value) -> Value {
    let mut cfg = cfg.clone();
    cfg["parameter"]["connection"] = Value::Array(vec![connection.clone()]);
    cfg
}

struct ReaderTask {
    cfg: Arc<Value>,
    source: usize,
    query: String,
    connection: Option<Box<dyn Conn>>,
}

struct Target {
    cfg: Arc<Value>,
    table: String,
    connection: Mutex<Option<Box<dyn Conn>>>,
}

impl Target {
    fn take_connection(&self, kind: DbKind) -> Result<Box<dyn Conn>> {
        let saved = self.connection.lock().unwrap().take();
        match saved {
            Some(conn) => Ok(conn),
            None => db::connect(kind, &self.cfg),
        }
    }
}

fn writer_targets(kind: DbKind, cfg: &Value) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    for connection in connections(cfg)? {
        let config = Arc::new(for_connection(cfg, connection));
        db::validate(kind, &config)?;
        for table in strings(&connection["table"], "writer table")? {
            targets.push(Target {
                cfg: Arc::clone(&config),
                table: table.to_owned(),
                connection: Mutex::new(None),
            });
        }
    }
    Ok(targets)
}

fn target_ids(readers: &[ReaderTask], sources: usize, targets: usize) -> Result<Vec<usize>> {
    if targets == 1 {
        return Ok(vec![0; readers.len()]);
    }
    if targets == readers.len() {
        return Ok((0..targets).collect());
    }
    ensure!(
        targets == sources,
        "Writer table count ({targets}) must be 1, match reader tasks ({}), or match logical sources ({sources})",
        readers.len()
    );
    Ok(readers.iter().map(|reader| reader.source).collect())
}

fn reader_tasks(kind: DbKind, cfg: &Value, channels: usize) -> Result<(Vec<ReaderTask>, usize)> {
    let params = &cfg["parameter"];
    let pre_sql = optional_strings(&params["preSql"], "reader preSql")?;
    let legacy = &params["querySql"];
    let mut groups = Vec::new();
    let mut source_count = 0;
    for connection in connections(cfg)? {
        let config = Arc::new(for_connection(cfg, connection));
        db::validate(kind, &config)?;
        let query_sql = &connection["querySql"];
        let (queries, tables) = if !query_sql.is_null() {
            (strings(query_sql, "connection.querySql")?, Vec::new())
        } else if !legacy.is_null() {
            let sql = legacy
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .context("parameter.querySql must be a non-empty string")?;
            (vec![sql], Vec::new())
        } else {
            (Vec::new(), strings(&connection["table"], "reader table")?)
        };
        source_count += queries.len() + tables.len();
        groups.push((config, queries, tables));
    }
    let table_count: usize = groups.iter().map(|(_, _, tables)| tables.len()).sum();
    let split_count = channels.div_ceil(table_count.max(1));
    let (columns, filter, split_pk) = if table_count > 0 {
        let columns = strings(&params["column"], "reader column")?.join(", ");
        let filter = if params["where"].is_null() {
            None
        } else {
            Some(params["where"].as_str().context("where must be a string")?)
                .filter(|clause| !clause.trim().is_empty())
        };
        let split_pk = if params["splitPk"].is_null() {
            None
        } else {
            Some(
                params["splitPk"]
                    .as_str()
                    .context("splitPk must be a string")?,
            )
            .filter(|key| !key.trim().is_empty())
        };
        (columns, filter, split_pk)
    } else {
        (String::new(), None, None)
    };
    let split_pk = split_pk.filter(|_| split_count > 1);
    let mut tasks = Vec::new();
    let mut source = 0;
    for (config, queries, tables) in groups {
        let mut conn = if !pre_sql.is_empty() || (!tables.is_empty() && split_pk.is_some()) {
            let mut conn = db::connect(kind, &config)?;
            execute_hooks(&mut *conn, &pre_sql, None)?;
            Some(conn)
        } else {
            None
        };
        for query in queries {
            tasks.push(ReaderTask {
                cfg: Arc::clone(&config),
                source,
                query: query.to_owned(),
                connection: conn.take(),
            });
            source += 1;
        }
        let first = tasks.len();
        for table in tables {
            let queries = if let Some(key) = split_pk {
                split::queries(
                    &kind,
                    conn.as_deref_mut().unwrap(),
                    table,
                    &columns,
                    filter,
                    key,
                    split_count,
                )?
            } else if let Some(filter) = filter {
                vec![format!("SELECT {columns} FROM {table} WHERE ({filter})")]
            } else {
                vec![format!("SELECT {columns} FROM {table}")]
            };
            for query in queries {
                tasks.push(ReaderTask {
                    cfg: Arc::clone(&config),
                    source,
                    query,
                    connection: None,
                });
            }
            source += 1;
        }
        if !pre_sql.is_empty() {
            if let Some(task) = tasks.get_mut(first) {
                task.connection = conn;
            }
        }
    }
    Ok((tasks, source_count))
}

fn execute_hooks(conn: &mut dyn Conn, statements: &[&str], table: Option<&str>) -> Result<()> {
    for sql in statements {
        if let Some(table) = table {
            conn.execute(&sql.replace("@table", table))?;
        } else {
            conn.execute(sql)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ErrorLimit {
    None,
    Records(u64),
    Fraction(f64),
}

impl ErrorLimit {
    fn new(cfg: &Value) -> Result<Self> {
        let value = &cfg["percentage"];
        let percentage = if value.is_null() {
            None
        } else {
            let limit = value
                .as_f64()
                .context("errorLimit.percentage must be a number")?;
            ensure!(
                (0.0..=1.0).contains(&limit),
                "errorLimit.percentage must be between 0 and 1"
            );
            Some(limit)
        };
        if let Some(limit) = cfg["record"].as_u64() {
            return Ok(Self::Records(limit));
        }
        ensure!(
            cfg["record"].is_null(),
            "errorLimit.record must be a non-negative integer"
        );
        Ok(percentage.map_or(Self::None, Self::Fraction))
    }

    fn check(self, read: u64, dirty: u64) -> Result<()> {
        match self {
            Self::Records(limit) => ensure!(
                dirty <= limit,
                "脏数据条数检查不通过，限制 {limit} 条，实际 {dirty} 条"
            ),
            Self::Fraction(limit) if read > 0 => {
                let fraction = dirty as f64 / read as f64;
                ensure!(
                    fraction <= limit,
                    "脏数据百分比检查不通过，限制 {:.2}%，实际 {:.2}%",
                    limit * 100.0,
                    fraction * 100.0
                );
            }
            _ => {}
        }
        Ok(())
    }
}

struct Pacer {
    records_per_second: u64,
    bytes_per_second: u64,
    schedule: Mutex<(Instant, Instant)>,
}

impl Pacer {
    fn new(cfg: &Value) -> Option<Self> {
        let records_per_second = cfg["record"].as_u64().unwrap_or(0);
        let bytes_per_second = cfg["byte"].as_u64().unwrap_or(0);
        if records_per_second == 0 && bytes_per_second == 0 {
            return None;
        }
        let now = Instant::now();
        Some(Self {
            records_per_second,
            bytes_per_second,
            schedule: Mutex::new((now, now)),
        })
    }

    fn wait(&self, bytes: u64, abort: &AtomicBool) {
        let deadline = {
            let mut schedule = self.schedule.lock().unwrap();
            let now = Instant::now();
            if self.records_per_second > 0 {
                schedule.0 = schedule.0.max(now)
                    + Duration::from_secs_f64(1.0 / self.records_per_second as f64);
            }
            if self.bytes_per_second > 0 {
                schedule.1 = schedule.1.max(now)
                    + Duration::from_secs_f64(bytes as f64 / self.bytes_per_second as f64);
            }
            schedule.0.max(schedule.1)
        };
        while !abort.load(Ordering::Relaxed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(100)));
        }
    }
}

struct Transfer<'a> {
    stats: &'a Stats,
    abort: &'a AtomicBool,
    pacer: Option<&'a Pacer>,
    limits: ErrorLimit,
    transforms: &'a Value,
    columns: &'a [String],
}

impl Transfer<'_> {
    fn run(
        &self,
        reader_kind: DbKind,
        task: ReaderTask,
        writer_kind: DbKind,
        target: &Target,
    ) -> Result<bool> {
        let mut reader = match task.connection {
            Some(conn) => conn,
            None => db::connect(reader_kind, &task.cfg)?,
        };
        let mut writer = target.take_connection(writer_kind)?;
        let columns = self.columns;
        const BATCH_SIZE: usize = 1_000;
        let mut batch = Vec::with_capacity(BATCH_SIZE);
        let mut stopped = false;
        let read_result = reader.read_rows(&task.query, &mut |mut record| {
            if self.abort.load(Ordering::Relaxed) {
                stopped = true;
                bail!("Job cancelled");
            }
            self.stats.add_read(1, record.byte_size() as u64);
            if self.transform(&mut record)? {
                // Throttle records handed to the writer, using their transformed size.
                if let Some(pacer) = self.pacer {
                    pacer.wait(record.byte_size() as u64, self.abort);
                }
                if self.abort.load(Ordering::Relaxed) {
                    stopped = true;
                    bail!("Job cancelled");
                }
                ensure!(
                    record.columns.len() == columns.len(),
                    "Reader and writer column counts differ"
                );
                batch.push(record);
                if batch.len() == BATCH_SIZE {
                    self.write(&mut *writer, &target.table, columns, &mut batch)?;
                }
            }
            Ok(())
        });
        if stopped {
            return Ok(false);
        }
        read_result?;
        if self.abort.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if !batch.is_empty() {
            self.write(&mut *writer, &target.table, columns, &mut batch)?;
        }
        *target.connection.lock().unwrap() = Some(writer);
        Ok(true)
    }

    fn transform(&self, record: &mut Record) -> Result<bool> {
        if let Some(transforms) = self.transforms.as_array() {
            for cfg in transforms {
                let index = cfg["parameter"]["columnIndex"].as_u64().unwrap_or(0) as usize;
                let Some(column) = record.columns.get_mut(index) else {
                    continue;
                };
                let name = cfg["name"].as_str().unwrap_or("");
                match transform::apply_transform(column.clone(), name, &cfg["parameter"]) {
                    Ok(Some(value)) => *column = value,
                    Ok(None) => {
                        self.stats.add_filtered(1);
                        return Ok(false);
                    }
                    Err(error) => {
                        eprintln!("Transform error: {error}");
                        self.dirty(1)?;
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    fn write(
        &self,
        writer: &mut dyn Conn,
        table: &str,
        columns: &[String],
        batch: &mut Vec<Record>,
    ) -> Result<()> {
        let bytes = batch.iter().map(|row| row.byte_size() as u64).sum();
        let written = writer.insert_batch(table, columns, batch)?;
        self.stats.add_write(written as u64, bytes);
        self.dirty((batch.len() - written) as u64)?;
        batch.clear();
        Ok(())
    }

    fn dirty(&self, count: u64) -> Result<()> {
        if count > 0 {
            let dirty = self.stats.dirty_records.fetch_add(count, Ordering::Relaxed) + count;
            if matches!(self.limits, ErrorLimit::Records(_)) {
                self.limits.check(0, dirty)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_configured_connections_and_prioritizes_query_arrays() {
        let cfg = json!({"parameter": {
            "column": ["id"], "where": "id > 2", "splitPk": "id",
            "connection": [
                {"jdbcUrl": ["jdbc:postgresql://localhost/source_a"], "table": ["ignored"],
                 "querySql": ["SELECT 1", "SELECT 2"]},
                {"jdbcUrl": ["jdbc:postgresql://localhost/source_b"], "table": ["a", "b"]}
            ]
        }});
        let (tasks, source_count) = reader_tasks(DbKind::Postgres, &cfg, 2).unwrap();
        assert_eq!(source_count, 4);
        assert_eq!(
            tasks
                .iter()
                .map(|task| task.query.as_str())
                .collect::<Vec<_>>(),
            [
                "SELECT 1",
                "SELECT 2",
                "SELECT id FROM a WHERE (id > 2)",
                "SELECT id FROM b WHERE (id > 2)"
            ]
        );
        assert_eq!(
            tasks[3].cfg["parameter"]["connection"][0]["jdbcUrl"][0],
            "jdbc:postgresql://localhost/source_b"
        );
        assert_eq!(target_ids(&tasks, source_count, 1).unwrap(), [0, 0, 0, 0]);
        assert_eq!(target_ids(&tasks, source_count, 4).unwrap(), [0, 1, 2, 3]);
        assert!(target_ids(&tasks, source_count, 3).is_err());
    }

    #[test]
    fn validates_percentage_fraction_and_prioritizes_record_limit() {
        let fraction = ErrorLimit::new(&json!({"percentage": 0.02})).unwrap();
        assert!(fraction.check(100, 2).is_ok());
        assert!(fraction.check(100, 3).is_err());
        let precedence = ErrorLimit::new(&json!({"record": 2, "percentage": 0})).unwrap();
        assert!(precedence.check(100, 2).is_ok());
        assert!(precedence.check(100, 3).is_err());
        assert!(ErrorLimit::new(&json!({"record": 1, "percentage": 1.2})).is_err());
    }
}
