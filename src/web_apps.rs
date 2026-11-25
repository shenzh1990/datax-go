use super::access_api::{authorized, require};
use super::{Api, ApiError, Shared, Store, data_api, input};
use crate::access::{description, label, same_name};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

type ApiResult<T> = Result<T, ApiError>;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Definition {
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: String,
    pub(super) org_id: u64,
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) endpoint_ids: Vec<u64>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Application {
    pub(super) id: u64,
    pub(super) definition: Definition,
    pub(super) secret_hash: String,
}

impl Application {
    fn client_id(&self) -> String {
        format!("app_{}", self.id)
    }

    fn public(&self) -> Value {
        let mut public = json!(self.definition);
        public["id"] = json!(self.id);
        public["clientId"] = json!(self.client_id());
        public
    }

    fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.definition.name,
            "orgId": self.definition.org_id,
            "enabled": self.definition.enabled,
        })
    }

    fn credentials(&self, secret: String) -> Value {
        let token = format!("{}.{secret}", self.client_id());
        json!({"application": self.public(), "clientSecret": secret, "token": token})
    }
}

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/apps", get(list).post(create))
        .route("/api/apps/:id", put(update).delete(delete))
        .route("/api/apps/:id/secret", post(rotate_secret))
}

pub(super) fn org_in_use(store: &Store, org_id: u64) -> bool {
    store
        .applications
        .iter()
        .any(|app| app.definition.org_id == org_id)
}

pub(super) fn remove_endpoint(store: &mut Store, endpoint_id: u64) {
    for app in &mut store.applications {
        app.definition.endpoint_ids.retain(|id| *id != endpoint_id);
    }
}

pub(super) fn for_endpoint(store: &Store, endpoint_id: u64) -> Vec<Value> {
    store
        .applications
        .iter()
        .filter(|app| app.definition.endpoint_ids.contains(&endpoint_id))
        .map(Application::summary)
        .collect()
}

pub(super) fn authorize(
    store: &Store,
    app_id: u64,
    candidate_hash: &str,
    endpoint_id: u64,
) -> ApiResult<()> {
    let app = store
        .applications
        .iter()
        .find(|app| {
            app.id == app_id
                && bool::from(app.secret_hash.as_bytes().ct_eq(candidate_hash.as_bytes()))
                && app.definition.enabled
        })
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "应用已停用或访问凭据无效"))?;
    if !app.definition.endpoint_ids.contains(&endpoint_id) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "应用未获准调用该接口"));
    }
    Ok(())
}

fn missing_app() -> ApiError {
    ApiError::missing("应用不存在")
}

fn needs_grant() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "当前账号缺少应用授权权限")
}

fn check_credentials(grants: &[String]) -> ApiResult<()> {
    if require(grants, "apps.grant") {
        Ok(())
    } else {
        Err(needs_grant())
    }
}

fn validate(store: &Store, id: Option<u64>, definition: &mut Definition) -> ApiResult<()> {
    definition.name = label(&definition.name, "应用名称")
        .map_err(|error| ApiError::invalid(error.to_string()))?;
    definition.description = description(&definition.description)
        .map_err(|error| ApiError::invalid(error.to_string()))?;
    if !store
        .access
        .organizations()
        .iter()
        .any(|org| org.id == definition.org_id)
    {
        return Err(ApiError::invalid("所属机构不存在"));
    }
    if store.applications.iter().any(|app| {
        Some(app.id) != id
            && app.definition.org_id == definition.org_id
            && same_name(&app.definition.name, &definition.name)
    }) {
        return Err(ApiError::conflict("同一机构中的应用名称已存在"));
    }
    definition.endpoint_ids.sort_unstable();
    definition.endpoint_ids.dedup();
    if !definition
        .endpoint_ids
        .iter()
        .all(|id| data_api::endpoint_exists(store, *id))
    {
        return Err(ApiError::invalid("选中的查询接口不存在"));
    }
    Ok(())
}

fn check_edit(grants: &[String], previous: &Definition, definition: &Definition) -> ApiResult<()> {
    if require(grants, "apps.grant") {
        return Ok(());
    }
    if definition.endpoint_ids != previous.endpoint_ids {
        return Err(needs_grant());
    }
    if !previous.endpoint_ids.is_empty()
        && (definition.enabled
            || definition.name != previous.name
            || definition.description != previous.description
            || definition.org_id != previous.org_id)
    {
        return Err(needs_grant());
    }
    Ok(())
}

async fn list(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, _) = authorized(&app, &headers, &["apps.view"])?;
    let store = &console.store;
    let organizations: Vec<_> = store
        .access
        .organizations()
        .iter()
        .map(|org| json!({"id": org.id, "name": org.name}))
        .collect();
    let applications: Vec<_> = store.applications.iter().map(Application::public).collect();
    Ok(Json(json!({
        "applications": applications,
        "organizations": organizations,
        "endpoints": data_api::endpoint_options(store),
    })))
}

async fn create(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["apps.manage"])?;
    check_credentials(&grants)?;
    let mut definition: Definition = input(&body)?;
    validate(&console.store, None, &mut definition)?;
    let (secret_hash, secret) = data_api::issue_token()?;
    let response = console.update(|store| {
        let id = store.new_id();
        let app = Application {
            id,
            definition,
            secret_hash,
        };
        let response = app.credentials(secret);
        store.applications.push(app);
        response
    })?;
    Ok(Json(response))
}

async fn update(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["apps.manage"])?;
    let previous = console
        .store
        .applications
        .iter()
        .find(|app| app.id == id)
        .ok_or_else(missing_app)?;
    let mut definition: Definition = input(&body)?;
    validate(&console.store, Some(id), &mut definition)?;
    check_edit(&grants, &previous.definition, &definition)?;
    let application = console.try_update(|store| {
        let app = store
            .applications
            .iter_mut()
            .find(|app| app.id == id)
            .ok_or_else(missing_app)?;
        app.definition = definition;
        Ok(app.public())
    })?;
    Ok(Json(json!({"application": application})))
}

async fn delete(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["apps.manage"])?;
    console.try_update(|store| {
        let index = store
            .applications
            .iter()
            .position(|app| app.id == id)
            .ok_or_else(missing_app)?;
        store.applications.remove(index);
        Ok(())
    })?;
    Ok(Json(json!({"ok": true})))
}

async fn rotate_secret(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["apps.manage"])?;
    check_credentials(&grants)?;
    let (secret_hash, secret) = data_api::issue_token()?;
    let response = console.try_update(|store| {
        let app = store
            .applications
            .iter_mut()
            .find(|app| app.id == id)
            .ok_or_else(missing_app)?;
        app.secret_hash = secret_hash;
        Ok(app.credentials(secret))
    })?;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn application() -> Application {
        Application {
            id: 1,
            definition: Definition {
                name: "Operations client".into(),
                description: String::new(),
                org_id: 8,
                enabled: true,
                endpoint_ids: vec![14, 18],
            },
            secret_hash: "test-secret-hash".into(),
        }
    }

    #[test]
    fn application_credentials_are_scoped_and_revoked_with_endpoint_binding() {
        let mut store = Store::default();
        store.applications.push(application());
        let app = &store.applications[0];
        let public = app.public();
        assert_eq!(public["clientId"], "app_1");
        assert!(public.get("secretHash").is_none());
        assert_eq!(app.credentials("secret".into())["token"], "app_1.secret");
        let saved = serde_json::to_string(&store).unwrap();
        let mut store: Store = serde_json::from_str(&saved).unwrap();
        let secret = "test-secret-hash";
        assert!(authorize(&store, 1, secret, 14).is_ok());
        assert_eq!(
            authorize(&store, 1, secret, 22).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            authorize(&store, 1, "wrong", 14).unwrap_err().0,
            StatusCode::UNAUTHORIZED
        );
        assert!(org_in_use(&store, 8));
        remove_endpoint(&mut store, 14);
        assert_eq!(
            authorize(&store, 1, secret, 14).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert!(authorize(&store, 1, secret, 18).is_ok());
        store.applications[0].definition.enabled = false;
        assert_eq!(
            authorize(&store, 1, secret, 18).unwrap_err().0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn unprivileged_app_managers_can_only_disable_bound_applications() {
        let mut previous = application().definition;
        let mut update = previous.clone();
        let manager = ["apps.manage".to_owned()];
        let credential_manager = ["apps.manage".to_owned(), "apps.grant".to_owned()];
        assert!(check_credentials(&manager).is_err());
        assert!(check_credentials(&credential_manager).is_ok());
        assert!(check_edit(&manager, &previous, &update).is_err());
        update.enabled = false;
        assert!(check_edit(&manager, &previous, &update).is_ok());
        update.org_id += 1;
        assert!(check_edit(&manager, &previous, &update).is_err());
        update.org_id = previous.org_id;
        update.endpoint_ids.pop();
        assert!(check_edit(&manager, &previous, &update).is_err());
        update.endpoint_ids = previous.endpoint_ids.clone();
        previous.enabled = false;
        update.enabled = true;
        assert!(check_edit(&manager, &previous, &update).is_err());
        assert!(check_edit(&credential_manager, &previous, &update).is_ok());
    }
}
