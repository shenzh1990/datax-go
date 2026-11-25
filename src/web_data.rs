use super::{
    Api, ApiError, ConnectionInput, Shared, Source, Store, check_connection, input,
    source_connection,
};
use crate::web_run;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use subtle::ConstantTimeEq;

use super::access_api::{authorized, require};
use super::apps;

type ApiResult<T> = Result<T, ApiError>;
const MAX_ROWS: u32 = 200;
const MAX_OFFSET: u32 = 100_000;
const MAX_FILTERS: usize = 32;
const MAX_COLUMNS: usize = 128;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/data/sources", get(sources))
        .route("/api/data/sources/:id/objects", get(objects))
        .route("/api/data/sources/:id/columns", get(columns))
        .route("/api/data/sources/:id/query", post(query))
        .route("/api/data/endpoints", get(endpoints).post(create))
        .route(
            "/api/data/endpoints/:id",
            axum::routing::put(update).delete(delete),
        )
        .route(
            "/api/data/endpoints/:id/token",
            post(rotate).delete(retire_legacy_token),
        )
        .route("/open/v1/:slug", get(published))
}

fn default_rows() -> u32 {
    50
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Definition {
    pub(super) name: String,
    pub(super) slug: String,
    pub(super) source_id: u64,
    pub(super) schema: String,
    pub(super) object: String,
    pub(super) columns: Vec<String>,
    #[serde(default)]
    pub(super) filters: Vec<String>,
    pub(super) order_by: Option<String>,
    #[serde(default)]
    pub(super) descending: bool,
    #[serde(default)]
    pub(super) enabled: bool,
    #[serde(default = "default_rows")]
    pub(super) max_rows: u32,
}

impl Definition {
    fn validate(&mut self) -> ApiResult<()> {
        self.name = self.name.trim().to_owned();
        self.slug = self.slug.trim().to_owned();
        if self.name.is_empty()
            || self.name.chars().count() > 120
            || self.name.chars().any(char::is_control)
        {
            return Err(ApiError::invalid("接口名称需为 1–120 个字符"));
        }
        if !valid_slug(&self.slug) {
            return Err(ApiError::invalid(
                "接口路径需为 1–80 个小写字母或数字，可用连字符分隔",
            ));
        }
        validate_relation(&self.schema, &self.object)?;
        validate_columns(&self.columns, MAX_COLUMNS)?;
        validate_columns(&self.filters, MAX_FILTERS)?;
        validate_page(self.max_rows, 0)?;
        if self.columns.is_empty() {
            return Err(ApiError::invalid("至少选择一个返回字段"));
        }
        if self
            .filters
            .iter()
            .chain(self.order_by.iter())
            .any(|field| !self.columns.contains(field))
        {
            return Err(ApiError::invalid("筛选和排序字段必须包含在返回字段中"));
        }
        Ok(())
    }

    fn same_fields(&self, other: &Self) -> bool {
        self.source_id == other.source_id
            && self.schema == other.schema
            && self.object == other.object
            && self.columns == other.columns
            && self.filters == other.filters
            && self.order_by == other.order_by
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Endpoint {
    pub(super) id: u64,
    pub(super) definition: Definition,
    #[serde(default)]
    pub(super) token_hash: Option<String>,
}

impl Endpoint {
    fn public(&self) -> Value {
        let mut item = json!(self.definition);
        item["id"] = json!(self.id);
        item["legacyTokenEnabled"] = json!(self.token_hash.is_some());
        item
    }
}

pub(super) fn endpoint_exists(store: &Store, id: u64) -> bool {
    store.endpoints.iter().any(|endpoint| endpoint.id == id)
}

pub(super) fn endpoint_options(store: &Store) -> Vec<Value> {
    store
        .endpoints
        .iter()
        .map(|endpoint| {
            json!({
                "id": endpoint.id,
                "name": endpoint.definition.name,
                "slug": endpoint.definition.slug,
                "enabled": endpoint.definition.enabled,
            })
        })
        .collect()
}

pub(super) fn source_is_used(store: &Store, source_id: u64) -> bool {
    store
        .endpoints
        .iter()
        .any(|endpoint| endpoint.definition.source_id == source_id)
}

pub(super) fn same_source(left: &ConnectionInput, right: &ConnectionInput) -> bool {
    left.kind == right.kind && left.jdbc_url == right.jdbc_url && left.username == right.username
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relation {
    schema: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DataQuery {
    schema: String,
    name: String,
    #[serde(default)]
    columns: Vec<String>,
    #[serde(default)]
    filters: BTreeMap<String, String>,
    order_by: Option<String>,
    #[serde(default)]
    descending: bool,
    #[serde(default = "default_rows")]
    limit: u32,
    #[serde(default)]
    offset: u32,
    #[serde(default, skip_serializing)]
    mapping_id: Option<u64>,
}

impl DataQuery {
    fn validate(&self) -> ApiResult<()> {
        validate_relation(&self.schema, &self.name)?;
        validate_columns(&self.columns, MAX_COLUMNS)?;
        validate_page(self.limit, self.offset)?;
        if self
            .order_by
            .as_deref()
            .is_some_and(|name| !valid_identifier(name))
            || self.filters.len() > MAX_FILTERS
            || self
                .filters
                .iter()
                .any(|(key, value)| !valid_identifier(key) || !valid_filter(value))
        {
            return Err(ApiError::invalid("筛选或排序参数无效"));
        }
        Ok(())
    }
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 80
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn valid_identifier(name: &str) -> bool {
    !name.is_empty() && name.len() <= 512 && !name.contains('\0')
}

fn valid_filter(value: &str) -> bool {
    value.len() <= 4096 && !value.contains('\0')
}

fn validate_relation(schema: &str, name: &str) -> ApiResult<()> {
    if !valid_identifier(schema) || !valid_identifier(name) {
        return Err(ApiError::invalid("请选择有效的表或视图"));
    }
    Ok(())
}

fn validate_columns(columns: &[String], max: usize) -> ApiResult<()> {
    if columns.len() > max
        || columns.iter().any(|name| !valid_identifier(name))
        || columns.iter().collect::<HashSet<_>>().len() != columns.len()
    {
        return Err(ApiError::invalid(format!("字段需唯一且不超过 {max} 个")));
    }
    Ok(())
}

fn validate_page(limit: u32, offset: u32) -> ApiResult<()> {
    if limit == 0 || limit > MAX_ROWS || offset > MAX_OFFSET {
        return Err(ApiError::invalid("每页需为 1–200 行，偏移量上限为 100000"));
    }
    Ok(())
}

async fn sources(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["data.view", "metadata.manage"])?;
    Ok(Json(
        json!({"sources": console.store.sources.iter().map(Source::summary).collect::<Vec<_>>() }),
    ))
}

fn connection(
    app: &Shared,
    headers: &HeaderMap,
    id: u64,
    grants: &[&str],
) -> ApiResult<ConnectionInput> {
    let (console, _, _) = authorized(app, headers, grants)?;
    source_connection(&console, id)
}

async fn objects(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    check_connection(
        connection(&app, &headers, id, &["data.view", "metadata.manage"])?,
        |source| {
            web_run::data_catalog(
                &source.kind,
                &source.jdbc_url,
                &source.username,
                source.password(),
            )
        },
    )
    .await
}

pub(super) async fn read_columns(connection: ConnectionInput, schema: String, name: String) -> Api {
    check_connection(connection, move |source| {
        web_run::data_columns(
            &source.kind,
            &source.jdbc_url,
            &source.username,
            source.password(),
            &schema,
            &name,
        )
    })
    .await
}

async fn columns(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(relation): Query<Relation>,
) -> Api {
    let connection = connection(&app, &headers, id, &["data.view", "metadata.manage"])?;
    validate_relation(&relation.schema, &relation.name)?;
    read_columns(connection, relation.schema, relation.name).await
}

async fn run_query(connection: ConnectionInput, data: DataQuery) -> Api {
    execute_query(connection, json!(data)).await
}

async fn execute_query(connection: ConnectionInput, data: Value) -> Api {
    check_connection(connection, move |source| {
        web_run::data_query(
            &source.kind,
            &source.jdbc_url,
            &source.username,
            source.password(),
            &data,
        )
    })
    .await
}

async fn query(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    let (source, data, projection) = {
        let (console, _, _) = authorized(&app, &headers, &["data.view"])?;
        let source = source_connection(&console, id)?;
        let mut data: DataQuery = input(&body)?;
        let projection = data
            .mapping_id
            .map(|mapping_id| {
                super::metadata::project(&console.store, mapping_id, id, &data.schema, &data.name)
            })
            .transpose()?;
        if let Some(projection) = &projection {
            data.columns.clone_from(&projection.source_columns);
        }
        data.validate()?;
        (source, data, projection)
    };
    let Some(projection) = projection else {
        return run_query(source, data).await;
    };
    let mut query = json!(data);
    query["expectedColumns"] = projection.expected_columns.clone();
    let Json(mut result) = execute_query(source, query).await?;
    projection.apply(&mut result)?;
    Ok(Json(result))
}

async fn endpoints(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, grants) = authorized(&app, &headers, &["apis.view"])?;
    let endpoints: Vec<_> = console
        .store
        .endpoints
        .iter()
        .map(|endpoint| {
            let mut item = endpoint.public();
            if require(&grants, "apps.view") {
                item["applications"] = json!(apps::for_endpoint(&console.store, endpoint.id));
            }
            item
        })
        .collect();
    Ok(Json(json!({"endpoints": endpoints})))
}

fn writer<'a>(
    app: &'a Shared,
    headers: &HeaderMap,
) -> ApiResult<std::sync::MutexGuard<'a, super::Console>> {
    let (console, _, grants) = authorized(app, headers, &["apis.manage"])?;
    if !require(&grants, "data.view") {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "发布和轮换接口需要浏览数据权限",
        ));
    }
    Ok(console)
}

fn get_endpoint(store: &Store, id: u64) -> ApiResult<&Endpoint> {
    store
        .endpoints
        .iter()
        .find(|endpoint| endpoint.id == id)
        .ok_or_else(|| ApiError::missing("接口不存在"))
}

fn slug_available(store: &Store, id: Option<u64>, slug: &str) -> ApiResult<()> {
    if store
        .endpoints
        .iter()
        .any(|endpoint| Some(endpoint.id) != id && endpoint.definition.slug == slug)
    {
        return Err(ApiError::conflict("接口路径已存在"));
    }
    Ok(())
}

fn token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

pub(super) fn issue_token() -> ApiResult<(String, String)> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(ApiError::internal)?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok((token_hash(&token), token))
}

async fn save(app: Shared, headers: HeaderMap, id: Option<u64>, body: Bytes) -> Api {
    let (mut definition, previous, source) = {
        let console = writer(&app, &headers)?;
        let mut definition: Definition = input(&body)?;
        definition.validate()?;
        slug_available(&console.store, id, &definition.slug)?;
        let previous = id
            .map(|id| get_endpoint(&console.store, id).cloned())
            .transpose()?;
        let source = console
            .store
            .source(definition.source_id)
            .ok_or_else(|| ApiError::missing("数据源不存在"))?
            .clone();
        (definition, previous, source)
    };
    if previous.as_ref().is_none_or(|old| {
        !definition.same_fields(&old.definition) || (definition.enabled && !old.definition.enabled)
    }) {
        let Json(metadata) = read_columns(
            source.connection.clone(),
            definition.schema.clone(),
            definition.object.clone(),
        )
        .await?;
        let available: HashSet<_> = metadata["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|column| column["name"].as_str())
            .collect();
        if definition
            .columns
            .iter()
            .any(|field| !available.contains(field.as_str()))
        {
            return Err(ApiError::invalid("所选字段在该表或视图中不存在"));
        }
    }
    if definition.order_by.is_none() {
        definition.descending = false;
    }
    let mut console = writer(&app, &headers)?;
    slug_available(&console.store, id, &definition.slug)?;
    if console
        .store
        .source(definition.source_id)
        .is_none_or(|current| current.updated_at != source.updated_at)
    {
        return Err(ApiError::conflict("数据源已变更，请重新加载字段"));
    }
    if let Some(mut previous) = previous {
        let id = previous.id;
        if get_endpoint(&console.store, id)? != &previous {
            return Err(ApiError::conflict("接口已变更，请刷新后重试"));
        }
        previous.definition = definition;
        let result = previous.public();
        console.update(|store| {
            *store
                .endpoints
                .iter_mut()
                .find(|endpoint| endpoint.id == id)
                .unwrap() = previous;
        })?;
        return Ok(Json(json!({"endpoint": result})));
    }
    let endpoint = console.update(|store| {
        let endpoint = Endpoint {
            id: store.new_id(),
            definition,
            token_hash: None,
        };
        let result = endpoint.public();
        store.endpoints.push(endpoint);
        result
    })?;
    Ok(Json(json!({"endpoint": endpoint})))
}

async fn create(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    save(app, headers, None, body).await
}

async fn update(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    save(app, headers, Some(id), body).await
}

async fn delete(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["apis.manage"])?;
    get_endpoint(&console.store, id)?;
    console.update(|store| {
        store.endpoints.retain(|endpoint| endpoint.id != id);
        apps::remove_endpoint(store, id);
    })?;
    Ok(Json(json!({"ok": true})))
}

async fn rotate(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let mut console = writer(&app, &headers)?;
    if get_endpoint(&console.store, id)?.token_hash.is_none() {
        return Err(ApiError::conflict("该接口使用应用凭据"));
    }
    let (token_hash, token) = issue_token()?;
    let endpoint = console.update(|store| {
        let endpoint = store
            .endpoints
            .iter_mut()
            .find(|endpoint| endpoint.id == id)
            .unwrap();
        endpoint.token_hash = Some(token_hash);
        endpoint.public()
    })?;
    Ok(Json(json!({"endpoint": endpoint, "token": token})))
}

async fn retire_legacy_token(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["apis.manage"])?;
    let endpoint = get_endpoint(&console.store, id)?;
    if endpoint.token_hash.is_none() {
        return Ok(Json(json!({"endpoint": endpoint.public()})));
    }
    let endpoint = console.update(|store| {
        let endpoint = store
            .endpoints
            .iter_mut()
            .find(|endpoint| endpoint.id == id)
            .unwrap();
        endpoint.token_hash = None;
        endpoint.public()
    })?;
    Ok(Json(json!({"endpoint": endpoint})))
}

fn invalid_token() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "接口未启用或访问令牌无效")
}

struct Bearer {
    app_id: Option<u64>,
    hash: String,
}

impl Bearer {
    fn authorize(&self, store: &Store, endpoint: &Endpoint) -> ApiResult<()> {
        if !endpoint.definition.enabled {
            return Err(invalid_token());
        }
        if let Some(app_id) = self.app_id {
            return apps::authorize(store, app_id, &self.hash, endpoint.id);
        }
        if endpoint
            .token_hash
            .as_ref()
            .is_some_and(|hash| bool::from(hash.as_bytes().ct_eq(self.hash.as_bytes())))
        {
            return Ok(());
        }
        Err(invalid_token())
    }
}

fn bearer(headers: &HeaderMap) -> ApiResult<Bearer> {
    let values = headers.get_all(header::AUTHORIZATION);
    let mut values = values.iter();
    let header = values.next().and_then(|value| value.to_str().ok());
    if values.next().is_some() {
        return Err(invalid_token());
    }
    let (scheme, token) = header
        .and_then(|value| value.split_once(' '))
        .ok_or_else(invalid_token)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(invalid_token());
    }
    let (app_id, secret) = if let Some((client_id, secret)) = token.split_once('.') {
        let app_id: u64 = client_id
            .strip_prefix("app_")
            .and_then(|id| id.parse().ok())
            .ok_or_else(invalid_token)?;
        if client_id != format!("app_{app_id}") {
            return Err(invalid_token());
        }
        (Some(app_id), secret)
    } else {
        (None, token)
    };
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid_token());
    }
    Ok(Bearer {
        app_id,
        hash: token_hash(secret),
    })
}

fn published_query(definition: &Definition, uri: &Uri) -> ApiResult<DataQuery> {
    if uri.query().is_some_and(|value| value.len() > 8192) {
        return Err(ApiError::invalid("查询参数超过大小上限"));
    }
    let Query(params) = Query::<Vec<(String, String)>>::try_from_uri(uri)
        .map_err(|_| ApiError::invalid("查询参数格式无效"))?;
    let mut limit = None;
    let mut offset = None;
    let mut filters = BTreeMap::new();
    for (key, value) in params {
        match key.as_str() {
            "limit" if limit.is_none() => {
                limit = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| ApiError::invalid("limit 必须是整数"))?,
                )
            }
            "offset" if offset.is_none() => {
                offset = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| ApiError::invalid("offset 必须是整数"))?,
                )
            }
            _ => {
                let field = key
                    .strip_prefix("filter.")
                    .filter(|field| definition.filters.iter().any(|allowed| allowed == field));
                let field =
                    field.ok_or_else(|| ApiError::invalid("接口不支持该查询参数或参数重复"))?;
                if filters.insert(field.to_owned(), value).is_some() {
                    return Err(ApiError::invalid("筛选参数重复"));
                }
            }
        }
    }
    let limit = limit.unwrap_or(definition.max_rows);
    if limit > definition.max_rows {
        return Err(ApiError::invalid(format!(
            "该接口每页最多 {} 行",
            definition.max_rows
        )));
    }
    let query = DataQuery {
        schema: definition.schema.clone(),
        name: definition.object.clone(),
        columns: definition.columns.clone(),
        filters,
        order_by: definition.order_by.clone(),
        descending: definition.descending,
        limit,
        offset: offset.unwrap_or(0),
        mapping_id: None,
    };
    query.validate()?;
    Ok(query)
}

async fn published(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    uri: Uri,
) -> Api {
    let candidate = bearer(&headers)?;
    let (endpoint, source) = {
        let console = app.lock().expect("console state");
        let endpoint = console
            .store
            .endpoints
            .iter()
            .find(|endpoint| endpoint.definition.slug == slug)
            .ok_or_else(invalid_token)?;
        candidate.authorize(&console.store, endpoint)?;
        (
            endpoint.clone(),
            source_connection(&console, endpoint.definition.source_id)
                .map_err(|_| invalid_token())?,
        )
    };
    let query = published_query(&endpoint.definition, &uri)?;
    let (limit, offset) = (query.limit, query.offset);
    let result = run_query(source, query).await;
    let console = app.lock().expect("console state");
    let current = console
        .store
        .endpoints
        .iter()
        .find(|current| current.id == endpoint.id && current.definition == endpoint.definition)
        .ok_or_else(invalid_token)?;
    candidate.authorize(&console.store, current)?;
    let Json(mut data) = result.map_err(|error| {
        if error.0 == StatusCode::BAD_GATEWAY {
            ApiError::new(StatusCode::BAD_GATEWAY, "数据源查询失败")
        } else {
            error
        }
    })?;
    data["limit"] = json!(limit);
    data["offset"] = json!(offset);
    Ok(Json(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_keeps_legacy_and_application_credentials_distinct() {
        let secret = "a".repeat(64);
        let parse = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::AUTHORIZATION,
                format!("Bearer {value}").parse().unwrap(),
            );
            bearer(&headers)
        };
        let legacy = parse(&secret).ok().unwrap();
        let application = parse(&format!("app_42.{secret}")).ok().unwrap();
        assert_eq!(legacy.app_id, None);
        assert_eq!(application.app_id, Some(42));
        assert_eq!(application.hash, legacy.hash);
        for client_id in ["other_42", "app_042", "app_-42", "app_18446744073709551616"] {
            assert!(parse(&format!("{client_id}.{secret}")).is_err());
        }
    }

    #[test]
    fn public_queries_use_only_configured_fields_and_page_size() {
        let definition: Definition = serde_json::from_value(json!({
            "name": "库存查询", "slug": "stock", "sourceId": 1,
            "schema": "public", "object": "inventory", "columns": ["id", "product name"],
            "filters": ["product name"], "orderBy": "id", "maxRows": 20,
        }))
        .unwrap();
        let request = |path: &str| published_query(&definition, &path.parse().unwrap());
        let query = request("/open/v1/stock?filter.product+name=tea%27s&offset=2")
            .ok()
            .unwrap();
        assert_eq!(query.filters["product name"], "tea's");
        assert_eq!((query.limit, query.offset), (20, 2));
        assert_eq!(query.columns, ["id", "product name"]);
        for suffix in [
            "limit=21",
            "limit=0",
            "offset=100001",
            "limit=1&limit=1",
            "filter.id=2",
            "filter.product+name=a&filter.product+name=b",
            "columns=secret",
        ] {
            assert!(request(&format!("/open/v1/stock?{suffix}")).is_err());
        }
    }
}
