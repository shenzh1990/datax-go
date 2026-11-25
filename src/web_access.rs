use super::{Api, ApiError, Console, Shared, input};
use crate::access::{
    Access, CustomPermission, LoginInput, OrgInput, PasswordDigest, Role, RoleInput,
    SESSION_SECONDS, UserInput, UserPublic, hash_password, is_builtin_permission,
};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::MutexGuard;

const COOKIE: &str = "datahub_session";
type ApiResult<T> = Result<T, ApiError>;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/auth/session", get(session))
        .route("/api/auth/setup", post(setup))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/access/state", get(state))
        .route("/api/access/users", post(create_user))
        .route(
            "/api/access/users/:id",
            put(update_user).delete(delete_user),
        )
        .route("/api/access/roles", post(create_role))
        .route(
            "/api/access/roles/:id",
            put(update_role).delete(delete_role),
        )
        .route("/api/access/roles/:id/permissions", put(set_permissions))
        .route("/api/access/permissions", post(create_permission))
        .route(
            "/api/access/permissions/:id",
            put(update_permission).delete(delete_permission),
        )
        .route("/api/access/organizations", post(create_org))
        .route(
            "/api/access/organizations/:id",
            put(update_org).delete(delete_org),
        )
}

fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE).then_some(value))
}

fn current_user(console: &Console, headers: &HeaderMap) -> Option<UserPublic> {
    let id = console.sessions.user_id(token(headers)?)?;
    console.store.access.user(id).filter(|user| user.enabled)
}

fn unauthenticated(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, message)
}

fn forbidden() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "当前账号没有所需权限")
}

pub(super) fn require(grants: &[String], permission: &str) -> bool {
    grants.iter().any(|grant| grant == permission)
}

pub(super) fn authorized<'a>(
    app: &'a Shared,
    headers: &HeaderMap,
    any: &[&str],
) -> ApiResult<(MutexGuard<'a, Console>, UserPublic, Vec<String>)> {
    let console = app.lock().expect("console state");
    let user =
        current_user(&console, headers).ok_or_else(|| unauthenticated("请先登录数据中台"))?;
    let grants = console.store.access.permissions(user.id);
    if !any.is_empty() && !any.iter().any(|permission| require(&grants, permission)) {
        return Err(forbidden());
    }
    Ok((console, user, grants))
}

fn session_value(console: &Console, user: Option<UserPublic>) -> Value {
    let permissions = user
        .as_ref()
        .map_or_else(Vec::new, |user| console.store.access.permissions(user.id));
    json!({"setupRequired": !console.store.access.initialized(), "user": user, "permissions": permissions})
}

fn cookie(value: &str, age: u64) -> String {
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}")
}

fn start_session(
    console: &mut Console,
    user: UserPublic,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let value = console
        .sessions
        .issue(user.id)
        .map_err(ApiError::internal)?;
    if let Some(old) = token(headers) {
        console.sessions.revoke(old);
    }
    Ok((
        [(header::SET_COOKIE, cookie(&value, SESSION_SECONDS))],
        Json(session_value(console, Some(user))),
    )
        .into_response())
}

async fn password_work<T: Send + 'static>(
    operation: impl FnOnce() -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    static ACTIVE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = ACTIVE
        .try_acquire()
        .map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "账号请求较多，请稍后再试"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(ApiError::internal)?
}

fn domain(error: anyhow::Error) -> ApiError {
    ApiError::invalid(error.to_string())
}

async fn digest(password: String) -> ApiResult<PasswordDigest> {
    password_work(move || hash_password(&password).map_err(domain)).await
}

async fn session(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let console = app.lock().expect("console state");
    Ok(Json(session_value(
        &console,
        current_user(&console, &headers),
    )))
}

#[derive(Deserialize)]
struct SetupInput {
    username: String,
    #[serde(default)]
    name: String,
    password: String,
}

async fn setup(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let already_setup = || ApiError::conflict("管理员账号已初始化");
    if app
        .lock()
        .expect("console state")
        .store
        .access
        .initialized()
    {
        return Err(already_setup());
    }
    let SetupInput {
        username,
        name,
        password,
    } = input(&body)?;
    let password = digest(password).await?;
    let mut console = app.lock().expect("console state");
    if console.store.access.initialized() {
        return Err(already_setup());
    }
    let name = if name.trim().is_empty() {
        &username
    } else {
        &name
    };
    let user = console.try_update(|store| {
        store
            .access
            .bootstrap_hashed(&username, name, password)
            .map_err(domain)
    })?;
    start_session(&mut console, user, &headers)
}

async fn login(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let LoginInput { username, password } = input(&body)?;
    let check = app
        .lock()
        .expect("console state")
        .store
        .access
        .login_check(&username);
    let mismatch = || unauthenticated("用户名或密码错误，或账号已停用");
    let check = password_work(move || {
        check
            .verify(&password)
            .then_some(check)
            .ok_or_else(mismatch)
    })
    .await?;
    let mut console = app.lock().expect("console state");
    let user = console
        .store
        .access
        .login_valid(&check)
        .and_then(|id| console.store.access.user(id))
        .ok_or_else(mismatch)?;
    start_session(&mut console, user, &headers)
}

async fn logout(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(token) = token(&headers) {
        app.lock().expect("console state").sessions.revoke(token);
    }
    ([(header::SET_COOKIE, cookie("", 0))], done()).into_response()
}

async fn state(State(app): State<Shared>, headers: HeaderMap) -> Api {
    let (console, _, grants) = authorized(
        &app,
        &headers,
        &[
            "users.view",
            "roles.view",
            "organizations.view",
            "permissions.view",
        ],
    )?;
    let mut value = console.store.access.public();
    if !require(&grants, "users.view") {
        value["users"] = json!([]);
    }
    if !require(&grants, "organizations.view") {
        value["organizations"] = if require(&grants, "users.view") {
            let names: Vec<_> = value["organizations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|org| json!({"id":org["id"], "name":org["name"]}))
                .collect();
            json!(names)
        } else {
            json!([])
        };
    }
    if !require(&grants, "roles.view") && !require(&grants, "permissions.view") {
        value["roles"] = if require(&grants, "users.view") {
            let names: Vec<_> = value["roles"]
                .as_array()
                .unwrap()
                .iter()
                .map(
                    |role| json!({"id":role["id"], "name":role["name"], "builtin":role["builtin"]}),
                )
                .collect();
            json!(names)
        } else {
            json!([])
        };
    }
    if !require(&grants, "permissions.view") {
        value["permissions"] = json!([]);
    }
    Ok(Json(value))
}

fn done() -> Json<Value> {
    Json(json!({"ok": true}))
}

fn within_grants(grants: &[String], requested: &[String]) -> ApiResult<()> {
    if requested
        .iter()
        .all(|permission| grants.contains(permission))
    {
        Ok(())
    } else {
        Err(forbidden())
    }
}

fn is_admin(access: &Access, role_ids: &[u64]) -> bool {
    role_ids
        .iter()
        .any(|id| access.role(*id).is_some_and(|role| role.builtin))
}

fn can_manage_user(
    access: &Access,
    actor: &UserPublic,
    grants: &[String],
    role_ids: &[u64],
) -> ApiResult<()> {
    if is_admin(access, role_ids) && !is_admin(access, &actor.role_ids) {
        return Err(forbidden());
    }
    within_grants(grants, &access.roles_permissions(role_ids))
}

async fn create_user(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    drop(authorized(&app, &headers, &["users.manage"])?);
    let mut data: UserInput = input(&body)?;
    let password = digest(data.password.take().unwrap_or_default()).await?;
    let (mut console, actor, grants) = authorized(&app, &headers, &["users.manage"])?;
    can_manage_user(&console.store.access, &actor, &grants, &data.role_ids)?;
    let user = console.try_update(|store| {
        store
            .access
            .create_user_hashed(data, password)
            .map_err(domain)
    })?;
    Ok(Json(json!(user)))
}

async fn update_user(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    drop(authorized(&app, &headers, &["users.manage"])?);
    let mut data: UserInput = input(&body)?;
    let password = match data.password.take().filter(|password| !password.is_empty()) {
        Some(password) => Some(digest(password).await?),
        None => None,
    };
    let (mut console, actor, grants) = authorized(&app, &headers, &["users.manage"])?;
    let access = &console.store.access;
    let target = access
        .user(id)
        .ok_or_else(|| ApiError::missing("用户不存在"))?;
    can_manage_user(access, &actor, &grants, &target.role_ids)?;
    can_manage_user(access, &actor, &grants, &data.role_ids)?;
    let (user, revoke) = console.try_update(|store| {
        store
            .access
            .update_user_hashed(id, data, password)
            .map_err(domain)
    })?;
    if revoke {
        console.sessions.revoke_user(id);
    }
    Ok(Json(json!(user)))
}

async fn delete_user(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, actor, grants) = authorized(&app, &headers, &["users.manage"])?;
    let access = &console.store.access;
    let target = access
        .user(id)
        .ok_or_else(|| ApiError::missing("用户不存在"))?;
    can_manage_user(access, &actor, &grants, &target.role_ids)?;
    console.try_update(|store| store.access.delete_user(id).map_err(domain))?;
    console.sessions.revoke_user(id);
    Ok(done())
}

#[derive(Deserialize)]
struct RoleForm {
    name: String,
    #[serde(default)]
    description: String,
    permissions: Option<Vec<String>>,
}

fn editable_role(access: &Access, grants: &[String], id: u64) -> ApiResult<Role> {
    let role = access
        .role(id)
        .ok_or_else(|| ApiError::missing("角色不存在"))?;
    if role.builtin {
        return Err(forbidden());
    }
    within_grants(grants, &access.roles_permissions(&[id]))?;
    Ok(role.clone())
}

fn proposed_grants(access: &Access, grants: &[String], requested: &[String]) -> ApiResult<()> {
    within_grants(
        grants,
        &access.effective_permissions(requested.iter().map(String::as_str)),
    )
}

async fn create_role(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["roles.manage"])?;
    let RoleForm {
        name,
        description,
        permissions,
    } = input(&body)?;
    let permissions = permissions.unwrap_or_default();
    if !permissions.is_empty() && !require(&grants, "permissions.manage") {
        return Err(forbidden());
    }
    proposed_grants(&console.store.access, &grants, &permissions)?;
    let data = RoleInput {
        name,
        description,
        permissions,
    };
    let role = console.try_update(|store| store.access.create_role(data).map_err(domain))?;
    Ok(Json(json!(role)))
}

async fn update_role(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["roles.manage"])?;
    let current = editable_role(&console.store.access, &grants, id)?;
    let RoleForm {
        name,
        description,
        permissions,
    } = input(&body)?;
    let mut permissions = permissions.unwrap_or_else(|| current.permissions.clone());
    permissions.sort_unstable();
    permissions.dedup();
    if permissions != current.permissions && !require(&grants, "permissions.manage") {
        return Err(forbidden());
    }
    proposed_grants(&console.store.access, &grants, &permissions)?;
    let data = RoleInput {
        name,
        description,
        permissions,
    };
    let role = console.try_update(|store| store.access.update_role(id, data).map_err(domain))?;
    Ok(Json(json!(role)))
}

#[derive(Deserialize)]
struct GrantForm {
    permissions: Vec<String>,
}

async fn set_permissions(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["permissions.manage"])?;
    let Role {
        name, description, ..
    } = editable_role(&console.store.access, &grants, id)?;
    let GrantForm { permissions } = input(&body)?;
    proposed_grants(&console.store.access, &grants, &permissions)?;
    let data = RoleInput {
        name,
        description,
        permissions,
    };
    let role = console.try_update(|store| store.access.update_role(id, data).map_err(domain))?;
    Ok(Json(json!(role)))
}

fn editable_permission<'a>(
    access: &'a Access,
    grants: &[String],
    id: &str,
) -> ApiResult<&'a CustomPermission> {
    if is_builtin_permission(id) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "内置权限不可更改"));
    }
    let permission = access
        .custom_permission(id)
        .ok_or_else(|| ApiError::missing("自定义权限不存在"))?;
    proposed_grants(access, grants, &permission.grants)?;
    Ok(permission)
}

async fn create_permission(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["permissions.manage"])?;
    let mut permission: CustomPermission = input(&body)?;
    permission.validate().map_err(domain)?;
    let access = &console.store.access;
    if access.custom_permission(&permission.id).is_some() {
        return Err(ApiError::conflict("权限标识已存在"));
    }
    proposed_grants(access, &grants, &permission.grants)?;
    let public = permission.public();
    console.update(|store| store.access.create_custom_permission(permission))?;
    Ok(Json(public))
}

async fn update_permission(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["permissions.manage"])?;
    let access = &console.store.access;
    let current = editable_permission(access, &grants, &id)?;
    let mut permission: CustomPermission = input(&body)?;
    if permission.id != id {
        return Err(ApiError::invalid("权限标识不可更改"));
    }
    permission.validate().map_err(domain)?;
    let next_grants = access.effective_permissions(permission.grants.iter().map(String::as_str));
    within_grants(&grants, &next_grants)?;
    if next_grants != access.effective_permissions(current.grants.iter().map(String::as_str)) {
        for role in access.roles_with_permission(&id) {
            within_grants(&grants, &access.roles_permissions(&[role.id]))?;
        }
    }
    let public = permission.public();
    console.update(|store| store.access.update_custom_permission(permission))?;
    Ok(Json(public))
}

async fn delete_permission(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["permissions.manage"])?;
    let access = &console.store.access;
    editable_permission(access, &grants, &id)?;
    if access.roles_with_permission(&id).next().is_some() {
        return Err(ApiError::conflict("该权限仍被角色使用，请先解除授权"));
    }
    console.update(|store| store.access.delete_custom_permission(&id))?;
    Ok(done())
}

async fn delete_role(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, grants) = authorized(&app, &headers, &["roles.manage"])?;
    editable_role(&console.store.access, &grants, id)?;
    console.try_update(|store| store.access.delete_role(id).map_err(domain))?;
    Ok(done())
}

async fn create_org(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["organizations.manage"])?;
    let data: OrgInput = input(&body)?;
    let org = console.try_update(|store| store.access.create_org(data).map_err(domain))?;
    Ok(Json(json!(org)))
}

async fn update_org(
    State(app): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Bytes,
) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["organizations.manage"])?;
    let data: OrgInput = input(&body)?;
    let org = console.try_update(|store| store.access.update_org(id, data).map_err(domain))?;
    Ok(Json(json!(org)))
}

async fn delete_org(State(app): State<Shared>, headers: HeaderMap, Path(id): Path<u64>) -> Api {
    let (mut console, _, _) = authorized(&app, &headers, &["organizations.manage"])?;
    if super::apps::org_in_use(&console.store, id) {
        return Err(ApiError::conflict("该机构仍有关联应用"));
    }
    console.try_update(|store| store.access.delete_org(id).map_err(domain))?;
    Ok(done())
}
