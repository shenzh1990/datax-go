use crate::access::{Access, Sessions};
use crate::web_run::{self, RunProcess};
use anyhow::{Context, Result, bail, ensure};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as RoutePath, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, TimeDelta, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "web_access.rs"]
mod access_api;
use access_api::authorized;
#[path = "web_apps.rs"]
mod apps;
#[path = "web_data.rs"]
mod data_api;
#[path = "web_metadata.rs"]
mod metadata;
#[path = "web_store.rs"]
mod store_db;
use store_db::StoreDb;

pub(crate) fn serve(port: u16, directory: &Path) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .await
                .context("无法启动数据中台监听")?;
            let port = listener.local_addr()?.port();
            let app = Arc::new(Mutex::new(Console::open(directory)?));
            let routes = Router::new()
                .route(
                    "/",
                    get(|| async {
                        asset(
                            "text/html; charset=utf-8",
                            include_bytes!("../web/index.html"),
                        )
                    }),
                )
                .route(
                    "/styles.css",
                    get(|| async {
                        asset(
                            "text/css; charset=utf-8",
                            include_bytes!("../web/styles.css"),
                        )
                    }),
                )
                .route(
                    "/app.js",
                    get(|| async {
                        asset(
                            "text/javascript; charset=utf-8",
                            include_bytes!("../web/app.js"),
                        )
                    }),
                )
                .route("/api/state", get(state))
                .route("/api/sources", post(create_source))
                .route("/api/sources/test", post(test_source_input))
                .route("/api/sources/:id", put(update_source).delete(delete_source))
                .route("/api/sources/:id/test", post(test_saved_source))
                .route(
                    "/api/sources/:id/tables",
                    get(source_tables).post(create_target_table),
                )
                .route("/api/sources/:id/columns", get(source_columns))
                .route("/api/jobs", post(create_job))
                .route("/api/jobs/preview", post(preview_job))
                .route("/api/jobs/:id", put(update_job).delete(delete_job))
                .route("/api/jobs/:id/json", get(job_json))
                .route("/api/jobs/:id/run", post(run_job))
                .route("/api/runs/:id", get(run_details))
                .route("/api/runs/:id/stop", post(stop_run))
                .merge(access_api::routes())
                .merge(data_api::routes())
                .merge(metadata::routes())
                .merge(apps::routes())
                .layer(DefaultBodyLimit::max(256 * 1024))
                .layer(middleware::from_fn_with_state(port, local_request))
                .with_state(Arc::clone(&app));
            let scheduler = Arc::clone(&app);
            let worker = tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tick.tick().await;
                    let mut console = scheduler.lock().expect("console state");
                    console.tick();
                }
            });
            eprintln!("数据中台 http://127.0.0.1:{port}");
            let result = axum::serve(listener, routes)
                .with_graceful_shutdown(shutdown_signal())
                .await;
            worker.abort();
            app.lock().expect("console state").shutdown();
            result.context("数据中台服务停止")
        })
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn asset(kind: &'static str, bytes: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, kind)], bytes).into_response()
}

async fn local_request(State(port): State<u16>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let Some(host) = host.filter(|host| allowed.iter().any(|allowed| host == allowed)) else {
        return ApiError::new(StatusCode::FORBIDDEN, "请通过本机地址访问控制台").into_response();
    };
    let same_origin = headers
        .get(header::ORIGIN)
        .is_none_or(|origin| origin == format!("http://{host}").as_str());
    if !same_origin {
        return ApiError::new(StatusCode::FORBIDDEN, "请求来源不匹配").into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        let json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
            });
        if !json {
            return ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "请求需要 application/json",
            )
            .into_response();
        }
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(header::CONTENT_SECURITY_POLICY, "default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'".parse().unwrap());
    response
}

type Shared = Arc<Mutex<Console>>;
type Api = std::result::Result<Json<Value>, ApiError>;

struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn missing(message: &'static str) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    fn conflict(message: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("数据中台: {error}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "操作失败，请查看控制台服务日志",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

fn input<T: DeserializeOwned>(body: &Bytes) -> std::result::Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|error| ApiError::invalid(format!("配置格式错误：{error}")))
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionInput {
    name: String,
    kind: String,
    jdbc_url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Deserialize)]
struct ConnectionTest {
    id: Option<u64>,
    #[serde(flatten)]
    input: ConnectionInput,
}

impl ConnectionInput {
    fn password(&self) -> &str {
        self.password.as_deref().unwrap_or_default()
    }

    fn retain_password(&mut self, saved: &Self) -> std::result::Result<(), ApiError> {
        if self.password.is_none() && !saved.password().is_empty() {
            if self.kind != saved.kind
                || self.jdbc_url != saved.jdbc_url
                || self.username != saved.username
            {
                return Err(ApiError::invalid(
                    "连接信息已更改，请重新输入密码或清除已保存的密码",
                ));
            }
            self.password.clone_from(&saved.password);
        }
        Ok(())
    }

    fn validate(mut self) -> Result<Self> {
        self.name = self.name.trim().to_owned();
        self.jdbc_url = self.jdbc_url.trim().to_owned();
        ensure!(!self.name.is_empty(), "请填写数据源名称");
        ensure!(
            self.name.len() <= 480
                && self.jdbc_url.len() <= 4096
                && self.username.len() <= 1024
                && self.password().len() <= 4096,
            "数据源配置字段超过长度上限"
        );
        let kind = match self.kind.as_str() {
            "mysql" => crate::db::DbKind::MySQL,
            "postgresql" => crate::db::DbKind::Postgres,
            "oracle" => crate::db::DbKind::Oracle,
            _ => bail!("请选择支持的数据库类型"),
        };
        crate::db::validate(
            kind,
            &json!({"parameter":{"connection":[{"jdbcUrl":self.jdbc_url}]}}),
        )?;
        Ok(self)
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    id: u64,
    #[serde(flatten)]
    connection: ConnectionInput,
    updated_at: DateTime<Utc>,
}

impl Source {
    fn summary(&self) -> Value {
        json!({"id": self.id, "name": self.connection.name, "kind": self.connection.kind})
    }

    fn public(&self) -> Value {
        json!({
            "id":self.id, "name":self.connection.name, "kind":self.connection.kind,
            "jdbcUrl":self.connection.jdbc_url, "username":self.connection.username,
            "hasPassword":!self.connection.password().is_empty(), "updatedAt":self.updated_at,
        })
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobInput {
    name: String,
    source_id: u64,
    target_id: u64,
    #[serde(default)]
    source_table: String,
    target_table: String,
    #[serde(default)]
    source_columns: Vec<String>,
    target_columns: Vec<String>,
    #[serde(default, rename = "where")]
    filter: String,
    #[serde(default)]
    query_sql: String,
    #[serde(default)]
    split_pk: String,
    #[serde(default = "one_channel")]
    channel: u32,
    #[serde(default)]
    error_limit: u64,
    #[serde(default)]
    write_mode: WriteMode,
    #[serde(default)]
    pre_sql: Vec<String>,
    #[serde(default)]
    post_sql: Vec<String>,
    interval_minutes: Option<u32>,
    #[serde(default)]
    enabled: bool,
}

fn one_channel() -> u32 {
    1
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum WriteMode {
    #[default]
    Insert,
    Replace,
    Update,
}

impl JobInput {
    fn validate(mut self) -> Result<Self> {
        for text in [
            &mut self.name,
            &mut self.source_table,
            &mut self.target_table,
            &mut self.filter,
            &mut self.query_sql,
            &mut self.split_pk,
        ] {
            *text = text.trim().to_owned();
        }
        for fields in [
            &mut self.source_columns,
            &mut self.target_columns,
            &mut self.pre_sql,
            &mut self.post_sql,
        ] {
            for text in fields.iter_mut() {
                *text = text.trim().to_owned();
            }
            fields.retain(|text| !text.is_empty());
        }
        ensure!(!self.name.is_empty(), "请填写任务名称");
        ensure!(!self.target_table.is_empty(), "请填写目标表");
        ensure!(
            !self.target_columns.is_empty()
                && self.target_columns.iter().all(|column| column != "*"),
            "请填写明确的目标列"
        );
        if self.query_sql.is_empty() {
            ensure!(
                !self.source_table.is_empty() && !self.source_columns.is_empty(),
                "请填写源表和源列，或提供查询 SQL"
            );
            ensure!(
                self.source_columns == ["*"]
                    || (self.source_columns.iter().all(|column| column != "*")
                        && self.source_columns.len() == self.target_columns.len()),
                "源列和目标列数量必须一致"
            );
        }
        ensure!((1..=32).contains(&self.channel), "通道数应为 1–32");
        ensure!(self.error_limit <= i64::MAX as u64, "脏数据上限过大");
        if let Some(interval) = self.interval_minutes {
            ensure!(
                (1..=525600).contains(&interval),
                "调度间隔应为 1–525600 分钟"
            );
        }
        ensure!(
            !self.enabled || self.interval_minutes.is_some(),
            "开启调度前请填写间隔"
        );
        Ok(self)
    }

    fn next_run(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.interval_minutes
            .filter(|_| self.enabled)
            .map(|minutes| now + TimeDelta::minutes(i64::from(minutes)))
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    id: u64,
    #[serde(flatten)]
    config: JobInput,
    next_run_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum RunStatus {
    Running,
    Success,
    Failed,
    Stopped,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Trigger {
    Manual,
    Scheduled,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    id: u64,
    job_id: u64,
    job_name: String,
    status: RunStatus,
    trigger: Trigger,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Store {
    next_id: u64,
    sources: Vec<Source>,
    jobs: Vec<Job>,
    runs: Vec<Run>,
    #[serde(default)]
    access: Access,
    #[serde(default)]
    endpoints: Vec<data_api::Endpoint>,
    #[serde(default)]
    applications: Vec<apps::Application>,
    #[serde(default)]
    standards: Vec<metadata::Standard>,
    #[serde(default)]
    metadata_mappings: Vec<metadata::Mapping>,
}

impl Store {
    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn source(&self, id: u64) -> Option<&Source> {
        self.sources.iter().find(|source| source.id == id)
    }

    fn job(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }

    fn plan(&self, job: &JobInput, secrets: bool) -> std::result::Result<Value, ApiError> {
        let (Some(source), Some(target)) = (self.source(job.source_id), self.source(job.target_id))
        else {
            return Err(ApiError::invalid("源数据源或目标数据源已不存在"));
        };
        if source.connection.jdbc_url == target.connection.jdbc_url
            && !job.source_table.is_empty()
            && job.source_table == job.target_table
        {
            return Err(ApiError::invalid("源表和目标表为同一张表"));
        }
        if target.connection.kind != "mysql" && job.write_mode != WriteMode::Insert {
            return Err(ApiError::invalid("覆盖和更新写入模式仅支持 MySQL 目标"));
        }
        let connection = |source: &Source, table: &str, columns: &[String]| {
            let mut params = json!({
                "username":source.connection.username,
                "column":columns,
                "connection":[{"jdbcUrl":[source.connection.jdbc_url], "table":[table]}],
            });
            if secrets {
                params["password"] = json!(source.connection.password());
            }
            params
        };
        let mut reader = connection(source, &job.source_table, &job.source_columns);
        if !job.query_sql.is_empty() {
            reader["connection"][0]
                .as_object_mut()
                .unwrap()
                .remove("table");
            reader.as_object_mut().unwrap().remove("column");
            reader["connection"][0]["querySql"] = json!([job.query_sql]);
        } else {
            if !job.filter.is_empty() {
                reader["where"] = json!(job.filter);
            }
            if !job.split_pk.is_empty() {
                reader["splitPk"] = json!(job.split_pk);
            }
        }
        let mut writer = connection(target, &job.target_table, &job.target_columns);
        if target.connection.kind == "mysql" {
            writer["writeMode"] = json!(job.write_mode);
        }
        if !job.pre_sql.is_empty() {
            writer["preSql"] = json!(job.pre_sql);
        }
        if !job.post_sql.is_empty() {
            writer["postSql"] = json!(job.post_sql);
        }
        Ok(json!({"job":{
            "setting":{"speed":{"channel":job.channel},"errorLimit":{"record":job.error_limit}},
            "content":[{
                "reader":{"name":format!("{}reader",source.connection.kind),"parameter":reader},
                "writer":{"name":format!("{}writer",target.connection.kind),"parameter":writer},
            }]
        }}))
    }
}

struct ActiveRun {
    id: u64,
    process: RunProcess,
    stop_requested: bool,
}

struct Console {
    directory: PathBuf,
    _lock: File,
    db: StoreDb,
    store: Store,
    sessions: Sessions,
    active: Option<ActiveRun>,
    dirty_run: Option<u64>,
}

fn private_options(path: &Path, options: &mut OpenOptions) -> std::io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn private_directory(directory: &Path) -> Result<()> {
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(directory)?;
    let metadata = fs::symlink_metadata(directory)?;
    ensure!(metadata.is_dir(), "DataX storage must be a directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o022 == 0,
            "DataX storage directory must not be writable by other accounts"
        );
    }
    Ok(())
}

impl Console {
    fn open(directory: &Path) -> Result<Self> {
        private_directory(directory).context("Could not create the DataX storage directory")?;
        private_directory(&directory.join("runs"))?;
        let lock = private_options(
            &directory.join("store.lock"),
            OpenOptions::new().create(true).read(true).write(true),
        )?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .context("This DataX storage directory is already in use")?;
        let (db, store) = StoreDb::open(directory)?;
        Ok(Self {
            directory: directory.to_owned(),
            _lock: lock,
            db,
            store,
            sessions: Sessions::default(),
            active: None,
            dirty_run: None,
        })
    }

    fn update<T>(
        &mut self,
        change: impl FnOnce(&mut Store) -> T,
    ) -> std::result::Result<T, ApiError> {
        self.try_update(|store| Ok(change(store)))
    }

    fn try_update<T>(
        &mut self,
        change: impl FnOnce(&mut Store) -> std::result::Result<T, ApiError>,
    ) -> std::result::Result<T, ApiError> {
        let mut store = self.store.clone();
        let result = change(&mut store)?;
        self.db
            .save(&store, &self.store, self.dirty_run)
            .map_err(ApiError::internal)?;
        self.store = store;
        self.dirty_run = None;
        Ok(result)
    }

    fn log_path(&self, id: u64) -> PathBuf {
        self.directory.join("runs").join(format!("{id}.log"))
    }

    fn start(&mut self, id: u64, trigger: Trigger) -> Api {
        if self.active.is_some() {
            return Err(ApiError::conflict("已有任务运行中，请稍后再试"));
        }
        let job = self
            .store
            .job(id)
            .ok_or_else(|| ApiError::missing("同步任务不存在"))?;
        let value = self.store.plan(&job.config, true)?;
        let now = Utc::now();
        let next = job.config.next_run(now);
        let name = job.config.name.clone();
        let run = self.update(|store| {
            let run = Run {
                id: store.new_id(),
                job_id: id,
                job_name: name,
                status: RunStatus::Running,
                trigger,
                started_at: now,
                finished_at: None,
            };
            if matches!(trigger, Trigger::Scheduled) {
                store
                    .jobs
                    .iter_mut()
                    .find(|job| job.id == id)
                    .unwrap()
                    .next_run_at = next;
            }
            store.runs.push(run.clone());
            run
        })?;
        match web_run::start(&value, &self.log_path(run.id)) {
            Ok(process) => {
                self.active = Some(ActiveRun {
                    id: run.id,
                    process,
                    stop_requested: false,
                });
                Ok(Json(json!(run)))
            }
            Err(error) => {
                self.finish(run.id, RunStatus::Failed);
                Err(ApiError::internal(error))
            }
        }
    }

    fn finish(&mut self, id: u64, status: RunStatus) {
        if let Some(run) = self.store.runs.iter_mut().find(|run| run.id == id) {
            run.status = status;
            run.finished_at = Some(Utc::now());
            self.dirty_run = Some(id);
        }
    }

    fn tick(&mut self) {
        if let Some(active) = &mut self.active {
            let status = match active.process.try_wait() {
                Ok(Some(_)) if active.stop_requested => RunStatus::Stopped,
                Ok(Some(exit)) if exit.success() => RunStatus::Success,
                Ok(Some(_)) => RunStatus::Failed,
                Ok(None) => return,
                Err(error) => {
                    eprintln!("Could not check DataX run {}: {error}", active.id);
                    return;
                }
            };
            let id = active.id;
            self.active = None;
            self.finish(id, status);
        }
        if let Some(id) = self.dirty_run {
            if let Err(error) = self.db.save_run(&self.store, id) {
                eprintln!("DataX Web: {error:#}");
                return;
            }
            self.dirty_run = None;
        }
        let now = Utc::now();
        if let Some((id, _)) = self
            .store
            .jobs
            .iter()
            .filter_map(|job| {
                job.next_run_at
                    .filter(|time| *time <= now)
                    .map(|time| (job.id, time))
            })
            .min_by_key(|&(_, time)| time)
        {
            let _ = self.start(id, Trigger::Scheduled);
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut active) = self.active.take() {
            let status = match active.process.try_wait() {
                Ok(Some(_)) if active.stop_requested => RunStatus::Stopped,
                Ok(Some(exit)) if exit.success() => RunStatus::Success,
                Ok(Some(_)) => RunStatus::Failed,
                _ => {
                    let _ = active.process.kill();
                    let _ = active.process.wait();
                    RunStatus::Stopped
                }
            };
            self.finish(active.id, status);
        }
        if let Some(id) = self.dirty_run {
            if let Err(error) = self.db.save_run(&self.store, id) {
                eprintln!("DataX Web: {error:#}");
            }
        }
    }
}

async fn state(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, grants) = authorized(&app, &headers, &[])?;
    let can = |permission| access_api::require(&grants, permission);
    let sources: Vec<_> = if can("sources.view") {
        console.store.sources.iter().map(Source::public).collect()
    } else if can("jobs.view") {
        console.store.sources.iter().map(Source::summary).collect()
    } else {
        Vec::new()
    };
    let jobs = if can("jobs.view") {
        console.store.jobs.as_slice()
    } else {
        &[]
    };
    let runs: Vec<_> = if can("runs.view") {
        console.store.runs.iter().rev().collect()
    } else {
        Vec::new()
    };
    let mut result = json!({"sources": sources, "jobs": jobs, "runs": runs});
    if can("overview.view") {
        let week_ago = Utc::now() - TimeDelta::days(7);
        let activity: Vec<_> = console
            .store
            .runs
            .iter()
            .rev()
            .enumerate()
            .filter_map(|(index, run)| (index < 5 || run.started_at >= week_ago).then_some(run))
            .collect();
        result["overview"] = json!({
            "sourceCount": console.store.sources.len(),
            "jobCount": console.store.jobs.len(),
            "activity": activity,
        });
    }
    Ok(Json(result))
}

async fn create_source(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["sources.manage"])?;
    let connection = input::<ConnectionInput>(&body)?
        .validate()
        .map_err(|error| ApiError::invalid(error.to_string()))?;
    let source = console.update(|store| {
        let source = Source {
            id: store.new_id(),
            connection,
            updated_at: Utc::now(),
        };
        let result = source.public();
        store.sources.push(source);
        result
    })?;
    Ok(Json(source))
}

async fn update_source(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["sources.manage"])?;
    let connection = input::<ConnectionInput>(&body)?
        .validate()
        .map_err(|error| ApiError::invalid(error.to_string()))?;
    let previous = console
        .store
        .source(id)
        .ok_or_else(|| ApiError::missing("数据源不存在"))?;
    let mut source = Source {
        id,
        connection,
        updated_at: Utc::now(),
    };
    if data_api::source_is_used(&console.store, id)
        && !data_api::same_source(&source.connection, &previous.connection)
    {
        return Err(ApiError::conflict(
            "该数据源已发布查询接口，请先迁移或删除接口，再修改连接地址、类型或账号",
        ));
    }
    if metadata::source_is_used(&console.store, id)
        && !data_api::same_source(&source.connection, &previous.connection)
    {
        return Err(ApiError::conflict(
            "该数据源仍在元数据映射中使用，请先移除映射",
        ));
    }
    source.connection.retain_password(&previous.connection)?;
    let same_existing_table = console.store.jobs.iter().any(|job| {
        let config = &job.config;
        if config.source_id != id && config.target_id != id {
            return false;
        }
        let endpoint = |endpoint_id| {
            if endpoint_id == id {
                Some(source.connection.jdbc_url.as_str())
            } else {
                console
                    .store
                    .source(endpoint_id)
                    .map(|source| source.connection.jdbc_url.as_str())
            }
        };
        !config.source_table.is_empty()
            && config.source_table == config.target_table
            && endpoint(config.source_id) == endpoint(config.target_id)
    });
    if same_existing_table {
        return Err(ApiError::conflict("更新后已有任务会写入自身的源表"));
    }
    if source.connection.kind != "mysql"
        && console
            .store
            .jobs
            .iter()
            .any(|job| job.config.target_id == id && job.config.write_mode != WriteMode::Insert)
    {
        return Err(ApiError::conflict("已有同步任务使用 MySQL 专用写入模式"));
    }
    let public = source.public();
    console.update(|store| {
        *store
            .sources
            .iter_mut()
            .find(|source| source.id == id)
            .unwrap() = source;
    })?;
    Ok(Json(public))
}

async fn delete_source(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["sources.manage"])?;
    console
        .store
        .source(id)
        .ok_or_else(|| ApiError::missing("数据源不存在"))?;
    if data_api::source_is_used(&console.store, id) {
        return Err(ApiError::conflict("该数据源仍被查询接口使用"));
    }
    if metadata::source_is_used(&console.store, id) {
        return Err(ApiError::conflict(
            "该数据源仍在元数据映射中使用，请先移除映射",
        ));
    }
    if console
        .store
        .jobs
        .iter()
        .any(|job| job.config.source_id == id || job.config.target_id == id)
    {
        return Err(ApiError::conflict("该数据源仍被同步任务使用"));
    }
    console.update(|store| store.sources.retain(|source| source.id != id))?;
    Ok(Json(json!({"ok":true})))
}

fn source_connection(console: &Console, id: u64) -> std::result::Result<ConnectionInput, ApiError> {
    console
        .store
        .source(id)
        .map(|source| source.connection.clone())
        .ok_or_else(|| ApiError::missing("数据源不存在"))
}

async fn check_connection(
    connection: ConnectionInput,
    operation: impl FnOnce(&ConnectionInput) -> Result<Value> + Send + 'static,
) -> Api {
    static ACTIVE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = ACTIVE.try_acquire().map_err(|_| {
        ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "数据库连接请求较多，请稍后再试",
        )
    })?;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation(&connection).map_err(|error| {
            let mut message = format!("{error:#}");
            if !connection.password().is_empty() {
                message = message.replace(connection.password(), "[已隐藏]");
            }
            ApiError::new(StatusCode::BAD_GATEWAY, message)
        })
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(result))
}

fn test_connection(connection: &ConnectionInput) -> Result<Value> {
    web_run::test_source(
        &connection.kind,
        &connection.jdbc_url,
        &connection.username,
        connection.password(),
    )?;
    Ok(json!({"ok":true}))
}

async fn test_source_input(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let connection = {
        let (console, _, _) = authorized(&app, &headers, &["sources.manage"])?;
        let test = input::<ConnectionTest>(&body)?;
        let mut connection = test
            .input
            .validate()
            .map_err(|error| ApiError::invalid(error.to_string()))?;
        if connection.password.is_none() {
            if let Some(id) = test.id {
                let saved = source_connection(&console, id)?;
                connection.retain_password(&saved)?;
            }
        }
        connection
    };
    check_connection(connection, test_connection).await
}

async fn test_saved_source(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let connection = {
        let (console, _, _) = authorized(&app, &headers, &["sources.manage"])?;
        source_connection(&console, id)?
    };
    check_connection(connection, test_connection).await
}

fn require_metadata_header(headers: &HeaderMap) -> std::result::Result<(), ApiError> {
    if headers
        .get("x-datax-metadata")
        .is_some_and(|value| value == "1")
    {
        Ok(())
    } else {
        Err(ApiError::new(StatusCode::FORBIDDEN, "缺少元数据请求标识"))
    }
}

async fn source_tables(
    State(app): State<Shared>,
    RoutePath(id): RoutePath<u64>,
    headers: HeaderMap,
) -> Api {
    let connection = {
        let (console, _, _) = authorized(&app, &headers, &["sources.view", "jobs.manage"])?;
        require_metadata_header(&headers)?;
        source_connection(&console, id)?
    };
    check_connection(connection, |connection| {
        let details = web_run::source_tables(
            &connection.kind,
            &connection.jdbc_url,
            &connection.username,
            connection.password(),
        )?;
        let names: Vec<_> = details.iter().map(|table| table.name.as_str()).collect();
        Ok(json!({"tables": names, "tableDetails": details}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateTargetTable {
    source_id: u64,
    source_table: String,
    #[serde(default)]
    source_columns: Vec<String>,
    #[serde(default)]
    target_table: String,
}

async fn create_target_table(
    State(app): State<Shared>,
    RoutePath(id): RoutePath<u64>,
    headers: HeaderMap,
    body: Bytes,
) -> Api {
    let (source, target, request) = {
        let (console, _, _) = authorized(&app, &headers, &["jobs.manage"])?;
        require_metadata_header(&headers)?;
        let request: CreateTargetTable = input(&body)?;
        if request.source_table.trim().is_empty() {
            return Err(ApiError::invalid("请先填写读取表"));
        }
        (
            source_connection(&console, request.source_id)?,
            source_connection(&console, id)?,
            request,
        )
    };
    check_connection(source, move |source| {
        let schema = web_run::read_table_for_create(
            &source.kind,
            &source.jdbc_url,
            &source.username,
            source.password(),
            &request.source_table,
            &request.source_columns,
        )
        .context("读取表结构失败")?;
        web_run::create_target_table(
            &target.kind,
            &target.jdbc_url,
            &target.username,
            target.password(),
            &request.target_table,
            &schema,
        )
        .context("创建写入表失败")
    })
    .await
}

#[derive(Deserialize)]
struct ColumnQuery {
    table: String,
}

async fn source_columns(
    State(app): State<Shared>,
    RoutePath(id): RoutePath<u64>,
    Query(query): Query<ColumnQuery>,
    headers: HeaderMap,
) -> Api {
    let connection = {
        let (console, _, _) = authorized(&app, &headers, &["sources.view", "jobs.manage"])?;
        require_metadata_header(&headers)?;
        source_connection(&console, id)?
    };
    if query.table.trim().is_empty() {
        return Err(ApiError::invalid("请填写表名"));
    }
    check_connection(connection, move |connection| {
        let values = web_run::source_columns(
            &connection.kind,
            &connection.jdbc_url,
            &connection.username,
            connection.password(),
            &query.table,
        )?;
        Ok(json!({"columns":values}))
    })
    .await
}

fn job_input(body: &Bytes) -> std::result::Result<JobInput, ApiError> {
    input::<JobInput>(body)?
        .validate()
        .map_err(|error| ApiError::invalid(error.to_string()))
}

async fn create_job(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["jobs.manage"])?;
    let config = job_input(&body)?;
    console.store.plan(&config, false)?;
    let job = console.update(|store| {
        let now = Utc::now();
        let job = Job {
            id: store.new_id(),
            next_run_at: config.next_run(now),
            config,
            updated_at: now,
        };
        store.jobs.push(job.clone());
        job
    })?;
    Ok(Json(json!(job)))
}

async fn update_job(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["jobs.manage"])?;
    let config = job_input(&body)?;
    let previous = console
        .store
        .job(id)
        .ok_or_else(|| ApiError::missing("同步任务不存在"))?;
    console.store.plan(&config, false)?;
    let now = Utc::now();
    let next_run_at = if config.enabled == previous.config.enabled
        && config.interval_minutes == previous.config.interval_minutes
    {
        previous.next_run_at
    } else {
        config.next_run(now)
    };
    let job = Job {
        id,
        config,
        next_run_at,
        updated_at: now,
    };
    console
        .update(|store| *store.jobs.iter_mut().find(|job| job.id == id).unwrap() = job.clone())?;
    Ok(Json(json!(job)))
}

async fn delete_job(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["jobs.manage"])?;
    console
        .store
        .job(id)
        .ok_or_else(|| ApiError::missing("同步任务不存在"))?;
    if console
        .store
        .runs
        .iter()
        .any(|run| run.job_id == id && run.status == RunStatus::Running)
    {
        return Err(ApiError::conflict("请先停止运行中的同步任务"));
    }
    console.update(|store| store.jobs.retain(|job| job.id != id))?;
    Ok(Json(json!({"ok":true})))
}

async fn preview_job(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["jobs.manage"])?;
    Ok(Json(console.store.plan(&job_input(&body)?, false)?))
}

async fn job_json(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["jobs.view"])?;
    let job = console
        .store
        .job(id)
        .ok_or_else(|| ApiError::missing("同步任务不存在"))?;
    Ok(Json(console.store.plan(&job.config, false)?))
}

async fn run_job(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["jobs.run"])?;
    console.start(id, Trigger::Manual)
}

async fn run_details(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (run, path) = {
        let (console, _, _) = authorized(&app, &headers, &["runs.view"])?;
        let run = console
            .store
            .runs
            .iter()
            .find(|run| run.id == id)
            .ok_or_else(|| ApiError::missing("执行记录不存在"))?;
        (run.clone(), console.log_path(id))
    };
    let log = tokio::task::spawn_blocking(move || match fs::read(path) {
        Ok(log) => Ok(String::from_utf8_lossy(&log).into_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    })
    .await
    .map_err(ApiError::internal)?
    .map_err(ApiError::internal)?;
    let mut result = json!(run);
    result["log"] = json!(log);
    Ok(Json(result))
}

async fn stop_run(
    State(app): State<Shared>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<u64>,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["runs.stop"])?;
    if !console.store.runs.iter().any(|run| run.id == id) {
        return Err(ApiError::missing("执行记录不存在"));
    }
    let active = console
        .active
        .as_mut()
        .filter(|active| active.id == id)
        .ok_or_else(|| ApiError::conflict("任务已结束"))?;
    if !active.stop_requested {
        if active
            .process
            .try_wait()
            .map_err(ApiError::internal)?
            .is_some()
        {
            return Err(ApiError::conflict("任务已结束"));
        }
        active.process.kill().map_err(ApiError::internal)?;
        active.stop_requested = true;
    }
    Ok(Json(json!({"ok":true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_withholds_passwords_and_respects_target_write_mode() {
        let connection = |kind: &str, jdbc_url: &str| ConnectionInput {
            name: kind.to_owned(),
            kind: kind.to_owned(),
            jdbc_url: jdbc_url.to_owned(),
            username: "operator".to_owned(),
            password: Some("operator-secret".to_owned()),
        };
        let mut store = Store::default();
        for (id, connection) in [
            (
                1,
                connection("postgresql", "jdbc:postgresql://localhost/source"),
            ),
            (2, connection("mysql", "jdbc:mysql://localhost/target")),
        ] {
            store.sources.push(Source {
                id,
                connection,
                updated_at: Utc::now(),
            });
        }
        let build = |target_id| {
            serde_json::from_value::<JobInput>(json!({
                "name":"Copy", "sourceId":1, "targetId":target_id,
                "sourceTable":"original", "sourceColumns":["id"],
                "targetTable":"copy", "targetColumns":["id"], "writeMode":"update",
            }))
            .unwrap()
            .validate()
            .unwrap()
        };
        let job = build(2);
        let preview = store.plan(&job, false).ok().unwrap();
        let execution = store.plan(&job, true).ok().unwrap();
        assert!(store.sources[0].public().get("password").is_none());
        assert!(!preview.to_string().contains("operator-secret"));
        assert_eq!(
            preview["job"]["content"][0]["writer"]["parameter"]["writeMode"],
            "update"
        );
        assert_eq!(
            execution["job"]["content"][0]["reader"]["parameter"]["password"],
            "operator-secret"
        );
        assert!(store.plan(&build(1), false).is_err());
    }
}
