use super::access_api::authorized;
use super::{Api, ApiError, Shared, data_api, input};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Standard {
    pub(super) id: u64,
    pub(super) code: String,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) origin: Option<Origin>,
    pub(super) fields: Vec<Field>,
    pub(super) updated_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Origin {
    pub(super) source_id: u64,
    #[serde(default)]
    pub(super) source_name: String,
    pub(super) schema: String,
    pub(super) object: String,
    #[serde(default)]
    pub(super) kind: String,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Field {
    pub(super) name: String,
    pub(super) data_type: String,
    pub(super) nullable: bool,
    #[serde(default)]
    pub(super) description: String,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Mapping {
    pub(super) id: u64,
    pub(super) standard_id: u64,
    pub(super) origin: Origin,
    pub(super) fields: Vec<FieldMapping>,
    pub(super) updated_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FieldMapping {
    pub(super) source_field: String,
    pub(super) standard_field: String,
}

#[path = "web_metadata_mapping.rs"]
mod mapping;
pub(super) use mapping::{project, source_is_used};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Definition {
    code: String,
    name: String,
    #[serde(default)]
    description: String,
    origin: Option<Origin>,
    fields: Vec<Field>,
    #[serde(default)]
    refresh_origin: bool,
}

type ApiResult<T> = Result<T, ApiError>;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/metadata", get(list).post(create))
        .route("/api/metadata/:id", put(update).delete(delete))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .merge(mapping::routes())
}

fn domain(error: anyhow::Error) -> ApiError {
    ApiError::invalid(error.to_string())
}

impl Definition {
    fn validate(&mut self) -> ApiResult<()> {
        self.code = self.code.trim().to_owned();
        if !matches!(self.code.as_bytes(), [first, ..] if first.is_ascii_alphanumeric())
            || self.code.len() > 80
            || !self
                .code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(ApiError::invalid(
                "标准编码需以字母或数字开头，最多 80 位，可包含点、下划线和连字符",
            ));
        }
        self.name = crate::access::label(&self.name, "标准名称").map_err(domain)?;
        self.description = crate::access::description(&self.description).map_err(domain)?;
        if !(1..=2000).contains(&self.fields.len()) {
            return Err(ApiError::invalid("标准元数据需要 1–2000 个字段"));
        }
        let mut names = HashSet::new();
        for field in &mut self.fields {
            // Quoted catalog identifiers may contain leading or trailing spaces.
            if !identifier(&field.name, 512) || !names.insert(field.name.as_str()) {
                return Err(ApiError::invalid("字段名称不能为空、重复或超过 512 个字符"));
            }
            field.data_type = field.data_type.trim().to_owned();
            if !identifier(&field.data_type, 256) {
                return Err(ApiError::invalid("字段类型不能为空或超过 256 个字符"));
            }
            field.description = crate::access::description(&field.description).map_err(domain)?;
        }
        if let Some(origin) = &self.origin {
            if !identifier(&origin.schema, 512) || !identifier(&origin.object, 512) {
                return Err(ApiError::invalid("请选择有效的来源表或视图"));
            }
        }
        Ok(())
    }
}

fn identifier(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().count() <= max && !text.contains('\0')
}

fn missing_standard() -> ApiError {
    ApiError::missing("标准元数据不存在")
}

fn check_code(store: &super::Store, current: Option<u64>, code: &str) -> ApiResult<()> {
    if store
        .standards
        .iter()
        .any(|standard| Some(standard.id) != current && standard.code.eq_ignore_ascii_case(code))
    {
        return Err(ApiError::conflict("标准编码已存在"));
    }
    Ok(())
}

async fn list(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["metadata.view"])?;
    Ok(Json(json!({"standards": console.store.standards})))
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

#[derive(Deserialize)]
struct DatasetMetadata {
    kind: String,
    columns: Vec<Field>,
}

async fn save(app: Shared, headers: HeaderMap, id: Option<u64>, body: Bytes) -> Api {
    let (mut definition, previous, source) = {
        let (console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
        let mut definition: Definition = input(&body)?;
        definition.validate()?;
        check_code(&console.store, id, &definition.code)?;
        let previous = id
            .map(|id| {
                console
                    .store
                    .standards
                    .iter()
                    .find(|item| item.id == id)
                    .cloned()
                    .ok_or_else(missing_standard)
            })
            .transpose()?;
        let same_origin = definition
            .origin
            .as_ref()
            .zip(previous.as_ref().and_then(|item| item.origin.as_ref()))
            .filter(|(now, old)| {
                now.source_id == old.source_id
                    && now.schema == old.schema
                    && now.object == old.object
            })
            .map(|(_, old)| old.clone());
        let source = if let Some(origin) = definition
            .origin
            .as_ref()
            .filter(|_| definition.refresh_origin || same_origin.is_none())
        {
            Some(
                console
                    .store
                    .source(origin.source_id)
                    .cloned()
                    .ok_or_else(|| ApiError::missing("数据源不存在"))?,
            )
        } else {
            definition.origin = same_origin;
            None
        };
        (definition, previous, source)
    };
    if let (Some(source), Some(origin)) = (&source, &mut definition.origin) {
        let Json(projection) = data_api::read_columns(
            source.connection.clone(),
            origin.schema.clone(),
            origin.object.clone(),
        )
        .await?;
        let projection: DatasetMetadata =
            serde_json::from_value(projection).map_err(ApiError::internal)?;
        if projection.columns.is_empty() {
            return Err(ApiError::invalid("来源表或视图没有可读取的字段"));
        }
        origin.source_name = source.connection.name.clone();
        origin.kind = projection.kind;
    }
    let (mut console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
    check_code(&console.store, id, &definition.code)?;
    if let Some(old) = &previous {
        let current = console
            .store
            .standards
            .iter()
            .find(|item| item.id == old.id)
            .ok_or_else(missing_standard)?;
        if current != old {
            return Err(ApiError::conflict("标准元数据已修改，请刷新后重试"));
        }
        let shape = |fields: Vec<Field>| {
            fields
                .into_iter()
                .map(|field| (field.name, field.data_type, field.nullable))
                .collect::<std::collections::HashSet<_>>()
        };
        if console
            .store
            .metadata_mappings
            .iter()
            .any(|mapping| mapping.standard_id == old.id)
            && shape(old.fields.clone()) != shape(definition.fields.clone())
        {
            return Err(ApiError::conflict(
                "请先解除该标准的数据集映射，再修改字段结构",
            ));
        }
    }
    if let Some(source) = &source {
        if console.store.source(source.id) != Some(source) {
            return Err(ApiError::conflict("来源数据源已修改，请重新提取字段"));
        }
    }
    let standard = console.update(|store| {
        let standard = Standard {
            id: id.unwrap_or_else(|| store.new_id()),
            code: definition.code,
            name: definition.name,
            description: definition.description,
            origin: definition.origin,
            fields: definition.fields,
            updated_at: Utc::now(),
        };
        if let Some(index) = store
            .standards
            .iter()
            .position(|item| item.id == standard.id)
        {
            store.standards[index] = standard.clone();
        } else {
            store.standards.push(standard.clone());
        }
        standard
    })?;
    Ok(Json(json!(standard)))
}

async fn delete(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
    if !console.store.standards.iter().any(|item| item.id == id) {
        return Err(missing_standard());
    }
    if console
        .store
        .metadata_mappings
        .iter()
        .any(|mapping| mapping.standard_id == id)
    {
        return Err(ApiError::conflict("该标准仍被数据集使用，请先解除映射"));
    }
    console.update(|store| store.standards.retain(|item| item.id != id))?;
    Ok(Json(json!({"ok":true})))
}
