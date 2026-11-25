use super::super::{Api, ApiError, Shared, Store, access_api::authorized, data_api, input};
use super::{
    DatasetMetadata, Field, FieldMapping, Mapping, Origin, Standard, identifier, missing_standard,
};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

type ApiResult<T> = Result<T, ApiError>;
const MAX_MAPPED_FIELDS: usize = 128;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Dataset {
    standard_id: u64,
    origin: Origin,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MappingInput {
    standard_id: u64,
    origin: Origin,
    mode: Mode,
    #[serde(default)]
    fields: Vec<FieldMapping>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Auto,
    Manual,
}

pub(in crate::web) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/metadata/mappings", get(list).post(create))
        .route("/api/metadata/mappings/suggest", post(suggest))
        .route("/api/metadata/mappings/:id", put(update).delete(delete))
}

pub(in crate::web) fn source_is_used(store: &Store, source_id: u64) -> bool {
    store
        .metadata_mappings
        .iter()
        .any(|mapping| mapping.origin.source_id == source_id)
}

fn by_id(store: &Store, id: u64) -> ApiResult<&Mapping> {
    store
        .metadata_mappings
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| ApiError::missing("数据集映射不存在"))
}

fn standard(store: &Store, id: u64) -> ApiResult<&Standard> {
    store
        .standards
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(missing_standard)
}

fn public(store: &Store, mapping: &Mapping) -> Value {
    let mut value = json!(mapping);
    if let Ok(standard) = standard(store, mapping.standard_id) {
        value["standardName"] = json!(standard.name);
    }
    value
}

fn same_dataset(first: &Origin, second: &Origin) -> bool {
    first.source_id == second.source_id
        && first.schema == second.schema
        && first.object == second.object
}

fn available(store: &Store, origin: &Origin, id: Option<u64>) -> ApiResult<()> {
    if store
        .metadata_mappings
        .iter()
        .any(|item| Some(item.id) != id && same_dataset(&item.origin, origin))
    {
        return Err(ApiError::conflict("该数据集已有标准映射，请编辑已有映射"));
    }
    Ok(())
}

fn compatible(source: &Field, target: &Field) -> bool {
    (!source.nullable || target.nullable)
        && crate::web_meta::compatible_types(&source.data_type, &target.data_type)
}

fn matching_key(name: &str) -> String {
    name.chars()
        .filter(|ch| !ch.is_whitespace() && !matches!(ch, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn proposed(source: &[Field], targets: &[Field]) -> Vec<FieldMapping> {
    let mut used = HashSet::new();
    let mut result = Vec::new();
    // Reserve exact matches before considering normalized names.
    for exact in [true, false] {
        for target in targets {
            if !exact
                && result
                    .iter()
                    .any(|pair: &FieldMapping| pair.standard_field == target.name)
            {
                continue;
            }
            let key = matching_key(&target.name);
            if !exact
                && (key.is_empty()
                    || targets
                        .iter()
                        .filter(|field| matching_key(&field.name) == key)
                        .count()
                        != 1)
            {
                continue;
            }
            let mut candidates = source.iter().filter(|field| {
                !used.contains(field.name.as_str())
                    && compatible(field, target)
                    && if exact {
                        field.name == target.name
                    } else {
                        matching_key(&field.name) == key
                    }
            });
            if let Some(field) = candidates.next() {
                if candidates.next().is_none() {
                    used.insert(field.name.as_str());
                    result.push(FieldMapping {
                        source_field: field.name.clone(),
                        standard_field: target.name.clone(),
                    });
                }
            }
        }
    }
    result
}

fn validated(
    pairs: Vec<FieldMapping>,
    source: &[Field],
    targets: &[Field],
) -> ApiResult<Vec<FieldMapping>> {
    if pairs.is_empty() || targets.len() > MAX_MAPPED_FIELDS {
        return Err(ApiError::invalid(
            "映射至少需要一个对应字段，标准最多 128 个字段",
        ));
    }
    let mut sources = HashSet::new();
    let mut targets_to_sources = HashMap::new();
    for pair in pairs {
        let field = source
            .iter()
            .find(|field| field.name == pair.source_field)
            .ok_or_else(|| ApiError::invalid("映射包含不存在的来源字段"))?;
        let target = targets
            .iter()
            .find(|target| target.name == pair.standard_field)
            .ok_or_else(|| ApiError::invalid("映射包含不存在的标准字段"))?;
        if !compatible(field, target) {
            return Err(ApiError::invalid(format!(
                "字段「{}」与「{}」的类型或空值约束不兼容",
                field.name, target.name
            )));
        }
        if !sources.insert(pair.source_field.clone())
            || targets_to_sources
                .insert(pair.standard_field.clone(), pair)
                .is_some()
        {
            return Err(ApiError::invalid("来源字段和标准字段必须一对一对应"));
        }
    }
    let mut ordered = Vec::new();
    for target in targets {
        match targets_to_sources.remove(&target.name) {
            Some(pair) => ordered.push(pair),
            None if !target.nullable => {
                return Err(ApiError::invalid(format!(
                    "必填字段「{}」缺少映射，请手动选择来源字段",
                    target.name
                )));
            }
            None => {}
        }
    }
    Ok(ordered)
}

async fn list(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["metadata.view", "data.view"])?;
    let mappings: Vec<_> = console
        .store
        .metadata_mappings
        .iter()
        .map(|mapping| public(&console.store, mapping))
        .collect();
    Ok(Json(json!({"mappings":mappings})))
}

async fn inspect(
    app: &Shared,
    headers: &HeaderMap,
    mut dataset: Dataset,
) -> ApiResult<(Origin, super::super::Source, Standard, DatasetMetadata)> {
    let (source, standard) = {
        let (console, _, _) = authorized(app, headers, &["metadata.manage"])?;
        let source = console
            .store
            .source(dataset.origin.source_id)
            .cloned()
            .ok_or_else(|| ApiError::missing("数据源不存在"))?;
        (
            source,
            standard(&console.store, dataset.standard_id)?.clone(),
        )
    };
    let origin = &mut dataset.origin;
    if !identifier(&origin.schema, 512) || !identifier(&origin.object, 512) {
        return Err(ApiError::invalid("请选择有效的来源表或视图"));
    }
    let Json(projection) = data_api::read_columns(
        source.connection.clone(),
        origin.schema.clone(),
        origin.object.clone(),
    )
    .await?;
    let projection: DatasetMetadata =
        serde_json::from_value(projection).map_err(ApiError::internal)?;
    origin.source_name = source.connection.name.clone();
    origin.kind = projection.kind.clone();
    Ok((dataset.origin, source, standard, projection))
}

async fn suggest(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (_, _, standard, projection) = inspect(&app, &headers, input(&body)?).await?;
    drop(authorized(&app, &headers, &["metadata.manage"])?);
    Ok(Json(
        json!({"fields":proposed(&projection.columns, &standard.fields)}),
    ))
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

async fn save(app: Shared, headers: HeaderMap, id: Option<u64>, body: Bytes) -> Api {
    let (data, previous) = {
        let (console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
        let data: MappingInput = input(&body)?;
        available(&console.store, &data.origin, id)?;
        let old = id
            .map(|id| by_id(&console.store, id).cloned())
            .transpose()?;
        (data, old)
    };
    let (origin, source, target, projection) = inspect(
        &app,
        &headers,
        Dataset {
            standard_id: data.standard_id,
            origin: data.origin,
        },
    )
    .await?;
    let pairs = match data.mode {
        Mode::Auto => proposed(&projection.columns, &target.fields),
        Mode::Manual => data.fields,
    };
    let fields = validated(pairs, &projection.columns, &target.fields)?;
    let (mut console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
    available(&console.store, &origin, id)?;
    if console.store.source(source.id) != Some(&source)
        || standard(&console.store, target.id)? != &target
        || previous
            .as_ref()
            .is_some_and(|old| by_id(&console.store, old.id).ok() != Some(old))
    {
        return Err(ApiError::conflict(
            "标准、来源数据源或映射已修改，请重新加载",
        ));
    }
    let result = console.update(|store| {
        let mapping = Mapping {
            id: id.unwrap_or_else(|| store.new_id()),
            standard_id: target.id,
            origin,
            fields,
            updated_at: Utc::now(),
        };
        let result = public(store, &mapping);
        if let Some(index) = store
            .metadata_mappings
            .iter()
            .position(|item| item.id == mapping.id)
        {
            store.metadata_mappings[index] = mapping;
        } else {
            store.metadata_mappings.push(mapping);
        }
        result
    })?;
    Ok(Json(result))
}

async fn delete(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["metadata.manage"])?;
    by_id(&console.store, id)?;
    console.update(|store| store.metadata_mappings.retain(|item| item.id != id))?;
    Ok(Json(json!({"ok":true})))
}

pub(in crate::web) struct Projection {
    pub(in crate::web) source_columns: Vec<String>,
    pub(in crate::web) expected_columns: Value,
    target_columns: Vec<String>,
    source_positions: Vec<Option<usize>>,
}

impl Projection {
    pub(in crate::web) fn apply(self, result: &mut Value) -> ApiResult<()> {
        let rows = result["rows"]
            .as_array_mut()
            .ok_or_else(|| ApiError::internal("查询返回了无效的行"))?;
        for row in rows {
            let values = row
                .as_array()
                .ok_or_else(|| ApiError::internal("查询返回了无效的列"))?;
            if values.len() != self.source_columns.len() {
                return Err(ApiError::internal("查询列数与标准映射不符"));
            }
            *row = Value::Array(
                self.source_positions
                    .iter()
                    .map(|position| position.map_or(Value::Null, |index| values[index].clone()))
                    .collect(),
            );
        }
        result["columns"] = json!(self.target_columns);
        Ok(())
    }
}

pub(in crate::web) fn project(
    store: &Store,
    id: u64,
    source_id: u64,
    schema: &str,
    object: &str,
) -> ApiResult<Projection> {
    let mapping = by_id(store, id)?;
    if mapping.origin.source_id != source_id
        || mapping.origin.schema != schema
        || mapping.origin.object != object
    {
        return Err(ApiError::invalid("所选标准映射不属于该数据集"));
    }
    let standard = standard(store, mapping.standard_id)?;
    let mut names = Vec::new();
    let mut expected = Vec::new();
    let mut positions = Vec::new();
    for target in &standard.fields {
        positions.push(mapping.fields.iter().find(|pair| pair.standard_field == target.name).map(|pair| {
            let index = names.len();
            names.push(pair.source_field.clone());
            expected.push(json!({"name":pair.source_field, "dataType":target.data_type, "nullable":target.nullable}));
            index
        }));
    }
    Ok(Projection {
        source_columns: names,
        expected_columns: Value::Array(expected),
        target_columns: standard
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        source_positions: positions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_exact_before_normalized_and_rejects_ambiguous_or_unsafe_fields() {
        let field = |name: &str, kind: &str, nullable| Field {
            name: name.into(),
            data_type: kind.into(),
            nullable,
            description: String::new(),
        };
        let source = [
            field("order_id", "integer", false),
            field("ROOM_NAME", "text", false),
            field("company-name", "text", false),
            field("company_name", "text", false),
            field("optional", "text", true),
        ];
        let target = [
            field("order_id", "bigint", false),
            field("roomName", "text", false),
            field("companyName", "text", true),
            field("optional", "text", false),
        ];
        let pairs = proposed(&source, &target);
        assert_eq!(
            pairs
                .iter()
                .map(|pair| pair.standard_field.as_str())
                .collect::<Vec<_>>(),
            ["order_id", "roomName"]
        );
        assert!(validated(pairs.clone(), &source, &target).is_err());
        assert!(validated(pairs, &source, &target[..3]).is_ok());
    }
}
