use anyhow::{Result, anyhow, ensure};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[path = "access_sqlite.rs"]
mod sqlite;

const ADMIN_ROLE: u64 = 1;
pub const SESSION_SECONDS: u64 = 12 * 60 * 60;

#[derive(Serialize)]
struct Permission {
    id: &'static str,
    name: &'static str,
    group: &'static str,
    description: &'static str,
}

const PERMISSIONS: &[Permission] = &[
    Permission {
        id: "overview.view",
        name: "查看运行概览",
        group: "运维工作台",
        description: "查看同步运行统计和最近执行。",
    },
    Permission {
        id: "sources.view",
        name: "查看数据源",
        group: "运维工作台",
        description: "查看数据库连接配置和表字段。",
    },
    Permission {
        id: "sources.manage",
        name: "管理数据源",
        group: "运维工作台",
        description: "新增、编辑、删除和测试数据库连接。",
    },
    Permission {
        id: "data.view",
        name: "浏览数据",
        group: "数据服务",
        description: "查看已接入数据源的表、视图、字段和查询结果。",
    },
    Permission {
        id: "metadata.view",
        name: "查看标准元数据",
        group: "数据服务",
        description: "查看已保存的标准元数据和字段定义。",
    },
    Permission {
        id: "metadata.manage",
        name: "管理标准元数据",
        group: "数据服务",
        description: "新增、编辑和删除标准元数据，读取数据源的表、视图和字段结构。",
    },
    Permission {
        id: "apis.view",
        name: "查看接口",
        group: "数据服务",
        description: "查看已配置的查询接口和调用方式。",
    },
    Permission {
        id: "apis.manage",
        name: "管理接口",
        group: "数据服务",
        description: "创建、编辑、停用和删除接口，轮换访问令牌。发布和轮换需要浏览数据权限。",
    },
    Permission {
        id: "apps.view",
        name: "查看应用",
        group: "数据服务",
        description: "查看机构所属的应用和接口授权。",
    },
    Permission {
        id: "apps.manage",
        name: "管理应用",
        group: "数据服务",
        description: "编辑未授权应用、停用和删除应用。创建应用、轮换密钥和维护已授权应用需要应用授权权限。",
    },
    Permission {
        id: "apps.grant",
        name: "授权应用",
        group: "数据服务",
        description: "与管理应用权限配合使用，创建应用、轮换密钥、分配接口和维护已授权应用。",
    },
    Permission {
        id: "jobs.view",
        name: "查看同步任务",
        group: "运维工作台",
        description: "查看同步配置和 DataX JSON。",
    },
    Permission {
        id: "jobs.manage",
        name: "管理同步任务",
        group: "运维工作台",
        description: "创建、修改和删除任务与运行计划。",
    },
    Permission {
        id: "jobs.run",
        name: "执行同步任务",
        group: "运维工作台",
        description: "手动运行已保存的同步任务。",
    },
    Permission {
        id: "runs.view",
        name: "查看执行记录",
        group: "运维工作台",
        description: "查看任务状态和执行日志。",
    },
    Permission {
        id: "runs.stop",
        name: "停止任务运行",
        group: "运维工作台",
        description: "停止正在执行的同步任务。",
    },
    Permission {
        id: "users.view",
        name: "查看用户",
        group: "系统管理",
        description: "查看账号状态、角色与组织。",
    },
    Permission {
        id: "users.manage",
        name: "管理用户",
        group: "系统管理",
        description: "新增、编辑和删除控制台账号。",
    },
    Permission {
        id: "roles.view",
        name: "查看角色",
        group: "系统管理",
        description: "查看角色和已分配的权限。",
    },
    Permission {
        id: "roles.manage",
        name: "管理角色",
        group: "系统管理",
        description: "新增、编辑和删除自定义角色。",
    },
    Permission {
        id: "organizations.view",
        name: "查看组织",
        group: "系统管理",
        description: "查看组织及其上下级关系。",
    },
    Permission {
        id: "organizations.manage",
        name: "管理组织",
        group: "系统管理",
        description: "新增、编辑和删除组织。",
    },
    Permission {
        id: "permissions.view",
        name: "查看权限",
        group: "系统管理",
        description: "查看可分配的系统权限。",
    },
    Permission {
        id: "permissions.manage",
        name: "管理权限与角色授权",
        group: "系统管理",
        description: "维护自定义权限项并为角色分配权限。",
    },
];

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPublic {
    pub id: u64,
    pub username: String,
    pub name: String,
    pub enabled: bool,
    pub org_id: Option<u64>,
    pub role_ids: Vec<u64>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct User {
    #[serde(flatten)]
    public: UserPublic,
    password_hash: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    pub username: String,
    pub name: String,
    pub enabled: bool,
    pub org_id: Option<u64>,
    #[serde(default)]
    pub role_ids: Vec<u64>,
    pub password: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Role {
    pub id: u64,
    pub name: String,
    pub description: String,
    pub permissions: Vec<String>,
    pub builtin: bool,
}

#[derive(Deserialize)]
pub struct RoleInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Org {
    pub id: u64,
    pub name: String,
    pub parent_id: Option<u64>,
    pub description: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgInput {
    pub name: String,
    pub parent_id: Option<u64>,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
pub struct LoginInput {
    pub username: String,
    pub password: String,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CustomPermission {
    pub id: String,
    pub name: String,
    pub group: String,
    #[serde(default)]
    pub description: String,
    pub grants: Vec<String>,
}

impl CustomPermission {
    pub fn validate(&mut self) -> Result<()> {
        let slug = self.id.strip_prefix("custom.").unwrap_or_default();
        ensure!(
            (1..=64).contains(&slug.len())
                && slug.split('-').all(|segment| {
                    !segment.is_empty()
                        && segment
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                }),
            "权限标识需使用 custom. 前缀及 1–64 个小写字母、数字或连字符"
        );
        self.name = label(&self.name, "权限名称")?;
        self.group = label(&self.group, "权限分组")?;
        self.description = description(&self.description)?;
        ensure!(!self.grants.is_empty(), "至少选择一项内置权限");
        ensure!(
            self.grants.iter().all(|grant| is_builtin_permission(grant)),
            "只能选择内置权限"
        );
        self.grants.sort_unstable();
        self.grants.dedup();
        Ok(())
    }

    pub fn public(&self) -> Value {
        let mut permission = json!(self);
        permission["builtin"] = json!(false);
        permission
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    next_id: u64,
    users: Vec<User>,
    roles: Vec<Role>,
    organizations: Vec<Org>,
    #[serde(default)]
    custom_permissions: Vec<CustomPermission>,
}

impl Access {
    pub fn initialized(&self) -> bool {
        !self.users.is_empty()
    }

    pub fn bootstrap_hashed(
        &mut self,
        username: &str,
        name: &str,
        password: PasswordDigest,
    ) -> Result<UserPublic> {
        ensure!(!self.initialized(), "已初始化管理员账号");
        let username = normalize_username(username)?;
        let name = label(name, "用户姓名")?;
        self.next_id = self.next_id.max(ADMIN_ROLE);
        let id = self.new_id()?;
        self.roles.push(Role {
            id: ADMIN_ROLE,
            name: "管理员".to_owned(),
            description: "内置角色，拥有控制台全部权限。".to_owned(),
            permissions: PERMISSIONS
                .iter()
                .map(|permission| permission.id.to_owned())
                .collect(),
            builtin: true,
        });
        let public = UserPublic {
            id,
            username,
            name,
            enabled: true,
            org_id: None,
            role_ids: vec![ADMIN_ROLE],
        };
        self.users.push(User {
            public: public.clone(),
            password_hash: password.0,
        });
        Ok(public)
    }

    fn new_id(&mut self) -> Result<u64> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow!("账号管理记录 ID 已达到上限"))?;
        Ok(self.next_id)
    }

    fn stored_user(&self, id: u64) -> Option<&User> {
        self.users.iter().find(|user| user.public.id == id)
    }

    pub fn user(&self, id: u64) -> Option<UserPublic> {
        self.stored_user(id).map(|user| user.public.clone())
    }

    pub fn organizations(&self) -> &[Org] {
        &self.organizations
    }

    pub fn role(&self, id: u64) -> Option<&Role> {
        self.roles.iter().find(|role| role.id == id)
    }

    pub fn permissions(&self, user_id: u64) -> Vec<String> {
        self.stored_user(user_id)
            .filter(|user| user.public.enabled)
            .map_or_else(Vec::new, |user| {
                self.roles_permissions(&user.public.role_ids)
            })
    }

    pub fn roles_permissions(&self, ids: &[u64]) -> Vec<String> {
        let roles: Vec<_> = ids.iter().filter_map(|id| self.role(*id)).collect();
        if roles.iter().any(|role| role.builtin) {
            return all_permissions();
        }
        self.effective_permissions(
            roles
                .iter()
                .flat_map(|role| role.permissions.iter().map(String::as_str)),
        )
    }

    pub fn effective_permissions<'a>(
        &self,
        granted: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        let mut direct = Vec::new();
        for id in granted {
            if let Some(permission) = self.custom_permission(id) {
                direct.extend(permission.grants.iter().map(String::as_str));
            } else {
                direct.push(id);
            }
        }
        PERMISSIONS
            .iter()
            .filter(|permission| {
                direct.iter().any(|granted_id| {
                    *granted_id == permission.id || implied_view(granted_id) == Some(permission.id)
                })
            })
            .map(|permission| permission.id.to_owned())
            .collect()
    }

    pub fn public(&self) -> Value {
        let mut roles = self.roles.clone();
        if let Some(admin) = roles.iter_mut().find(|role| role.builtin) {
            admin.permissions = all_permissions();
            admin.permissions.extend(
                self.custom_permissions
                    .iter()
                    .map(|permission| permission.id.clone()),
            );
        }
        let permissions = PERMISSIONS
            .iter()
            .map(|permission| {
                let mut permission = json!(permission);
                permission["builtin"] = json!(true);
                permission
            })
            .chain(self.custom_permissions.iter().map(CustomPermission::public))
            .collect::<Vec<_>>();
        json!({
            "users": self.users.iter().map(|user| &user.public).collect::<Vec<_>>(),
            "roles": roles,
            "organizations": self.organizations,
            "permissions": permissions,
        })
    }

    pub fn custom_permission(&self, id: &str) -> Option<&CustomPermission> {
        self.custom_permissions
            .iter()
            .find(|permission| permission.id == id)
    }

    pub fn roles_with_permission<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Role> {
        self.roles
            .iter()
            .filter(move |role| !role.builtin && role.permissions.iter().any(|grant| grant == id))
    }

    pub fn create_custom_permission(&mut self, permission: CustomPermission) {
        self.custom_permissions.push(permission);
    }

    pub fn update_custom_permission(&mut self, permission: CustomPermission) {
        let current = self
            .custom_permissions
            .iter_mut()
            .find(|current| current.id == permission.id)
            .expect("known custom permission");
        *current = permission;
    }

    pub fn delete_custom_permission(&mut self, id: &str) {
        self.custom_permissions
            .retain(|permission| permission.id != id);
    }

    pub fn login_check(&self, username: &str) -> LoginCheck {
        let user = normalize_username(username).ok().and_then(|name| {
            self.users
                .iter()
                .find(|user| user.public.username == name && user.public.enabled)
        });
        LoginCheck {
            credential: user.map(|user| {
                (
                    user.public.id,
                    user.public.username.clone(),
                    user.password_hash.clone(),
                )
            }),
        }
    }

    pub fn login_valid(&self, check: &LoginCheck) -> Option<u64> {
        let (id, username, hash) = check.credential.as_ref()?;
        self.stored_user(*id)
            .filter(|user| {
                user.public.enabled
                    && user.public.username == *username
                    && user.password_hash == *hash
            })
            .map(|user| user.public.id)
    }

    fn validate_user(&self, id: Option<u64>, input: &mut UserInput) -> Result<()> {
        input.username = normalize_username(&input.username)?;
        input.name = label(&input.name, "用户姓名")?;
        ensure!(
            !self
                .users
                .iter()
                .any(|user| Some(user.public.id) != id && user.public.username == input.username),
            "用户名已存在"
        );
        ensure!(
            input
                .org_id
                .is_none_or(|id| self.organizations.iter().any(|org| org.id == id)),
            "所选组织不存在"
        );
        input.role_ids.sort_unstable();
        input.role_ids.dedup();
        ensure!(
            input.role_ids.iter().all(|id| self.role(*id).is_some()),
            "所选角色不存在"
        );
        Ok(())
    }

    fn keep_admin(&self, id: u64, remains_admin: bool) -> Result<()> {
        let was_admin = self
            .stored_user(id)
            .is_some_and(|user| user.public.enabled && user.public.role_ids.contains(&ADMIN_ROLE));
        if was_admin && !remains_admin {
            ensure!(
                self.users.iter().any(|user| user.public.id != id
                    && user.public.enabled
                    && user.public.role_ids.contains(&ADMIN_ROLE)),
                "请保留至少一个启用的内置管理员"
            );
        }
        Ok(())
    }

    pub fn create_user_hashed(
        &mut self,
        mut input: UserInput,
        password: PasswordDigest,
    ) -> Result<UserPublic> {
        self.validate_user(None, &mut input)?;
        let public = UserPublic {
            id: self.new_id()?,
            username: input.username,
            name: input.name,
            enabled: input.enabled,
            org_id: input.org_id,
            role_ids: input.role_ids,
        };
        self.users.push(User {
            public: public.clone(),
            password_hash: password.0,
        });
        Ok(public)
    }

    pub fn update_user_hashed(
        &mut self,
        id: u64,
        mut input: UserInput,
        password: Option<PasswordDigest>,
    ) -> Result<(UserPublic, bool)> {
        self.validate_user(Some(id), &mut input)?;
        self.keep_admin(id, input.enabled && input.role_ids.contains(&ADMIN_ROLE))?;
        let user = self
            .users
            .iter_mut()
            .find(|user| user.public.id == id)
            .ok_or_else(|| anyhow!("用户不存在"))?;
        let revoke = password.is_some() || !input.enabled || input.username != user.public.username;
        if let Some(password) = password {
            user.password_hash = password.0;
        }
        user.public = UserPublic {
            id,
            username: input.username,
            name: input.name,
            enabled: input.enabled,
            org_id: input.org_id,
            role_ids: input.role_ids,
        };
        Ok((user.public.clone(), revoke))
    }

    pub fn delete_user(&mut self, id: u64) -> Result<()> {
        ensure!(self.stored_user(id).is_some(), "用户不存在");
        self.keep_admin(id, false)?;
        self.users.retain(|user| user.public.id != id);
        Ok(())
    }

    fn validate_role(&self, id: Option<u64>, input: &mut RoleInput) -> Result<()> {
        input.name = label(&input.name, "角色名称")?;
        input.description = description(&input.description)?;
        ensure!(
            !self
                .roles
                .iter()
                .any(|role| Some(role.id) != id && same_name(&role.name, &input.name)),
            "角色名称已存在"
        );
        ensure!(
            input
                .permissions
                .iter()
                .all(|id| is_builtin_permission(id) || self.custom_permission(id).is_some()),
            "包含未知权限"
        );
        input.permissions.sort_unstable();
        input.permissions.dedup();
        Ok(())
    }

    pub fn create_role(&mut self, mut input: RoleInput) -> Result<Role> {
        self.validate_role(None, &mut input)?;
        let role = Role {
            id: self.new_id()?,
            name: input.name,
            description: input.description,
            permissions: input.permissions,
            builtin: false,
        };
        self.roles.push(role.clone());
        Ok(role)
    }

    pub fn update_role(&mut self, id: u64, mut input: RoleInput) -> Result<Role> {
        self.validate_role(Some(id), &mut input)?;
        let role = self
            .roles
            .iter_mut()
            .find(|role| role.id == id)
            .ok_or_else(|| anyhow!("角色不存在"))?;
        ensure!(!role.builtin, "内置管理员角色不可编辑");
        *role = Role {
            id,
            name: input.name,
            description: input.description,
            permissions: input.permissions,
            builtin: false,
        };
        Ok(role.clone())
    }

    pub fn delete_role(&mut self, id: u64) -> Result<()> {
        let role = self.role(id).ok_or_else(|| anyhow!("角色不存在"))?;
        ensure!(!role.builtin, "内置管理员角色不可删除");
        ensure!(
            !self
                .users
                .iter()
                .any(|user| user.public.role_ids.contains(&id)),
            "该角色仍被用户使用"
        );
        self.roles.retain(|role| role.id != id);
        Ok(())
    }

    fn validate_org(&self, id: Option<u64>, input: &mut OrgInput) -> Result<()> {
        input.name = label(&input.name, "组织名称")?;
        input.description = description(&input.description)?;
        ensure!(
            !self.organizations.iter().any(|org| Some(org.id) != id
                && org.parent_id == input.parent_id
                && same_name(&org.name, &input.name)),
            "同级组织名称已存在"
        );
        let mut parent = input.parent_id;
        for _ in 0..self.organizations.len() {
            let Some(parent_id) = parent else { break };
            ensure!(Some(parent_id) != id, "上级组织不能是自身或下级组织");
            parent = self
                .organizations
                .iter()
                .find(|org| org.id == parent_id)
                .ok_or_else(|| anyhow!("上级组织不存在"))?
                .parent_id;
        }
        ensure!(parent.is_none(), "上级组织不存在或包含循环关系");
        Ok(())
    }

    pub fn create_org(&mut self, mut input: OrgInput) -> Result<Org> {
        self.validate_org(None, &mut input)?;
        let org = Org {
            id: self.new_id()?,
            name: input.name,
            parent_id: input.parent_id,
            description: input.description,
        };
        self.organizations.push(org.clone());
        Ok(org)
    }

    pub fn update_org(&mut self, id: u64, mut input: OrgInput) -> Result<Org> {
        self.validate_org(Some(id), &mut input)?;
        let org = self
            .organizations
            .iter_mut()
            .find(|org| org.id == id)
            .ok_or_else(|| anyhow!("组织不存在"))?;
        *org = Org {
            id,
            name: input.name,
            parent_id: input.parent_id,
            description: input.description,
        };
        Ok(org.clone())
    }

    pub fn delete_org(&mut self, id: u64) -> Result<()> {
        ensure!(
            self.organizations.iter().any(|org| org.id == id),
            "组织不存在"
        );
        ensure!(
            !self
                .organizations
                .iter()
                .any(|org| org.parent_id == Some(id)),
            "请先移动或删除下级组织"
        );
        ensure!(
            !self.users.iter().any(|user| user.public.org_id == Some(id)),
            "该组织仍有成员"
        );
        self.organizations.retain(|org| org.id != id);
        Ok(())
    }
}

pub fn is_builtin_permission(id: &str) -> bool {
    PERMISSIONS.iter().any(|permission| permission.id == id)
}

fn all_permissions() -> Vec<String> {
    PERMISSIONS
        .iter()
        .map(|permission| permission.id.to_owned())
        .collect()
}

fn implied_view(permission: &str) -> Option<&'static str> {
    match permission {
        "sources.manage" => Some("sources.view"),
        "metadata.manage" => Some("metadata.view"),
        "apis.manage" => Some("apis.view"),
        "apps.manage" | "apps.grant" => Some("apps.view"),
        "jobs.manage" | "jobs.run" => Some("jobs.view"),
        "runs.stop" => Some("runs.view"),
        "users.manage" => Some("users.view"),
        "roles.manage" => Some("roles.view"),
        "organizations.manage" => Some("organizations.view"),
        "permissions.manage" => Some("permissions.view"),
        _ => None,
    }
}

fn normalize_username(input: &str) -> Result<String> {
    let input = input.trim();
    ensure!(
        (3..=64).contains(&input.len())
            && input
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch)),
        "用户名需为 3–64 位字母、数字、点、下划线或连字符"
    );
    Ok(input.to_ascii_lowercase())
}

pub(crate) fn same_name(first: &str, second: &str) -> bool {
    first.to_lowercase() == second.to_lowercase()
}

pub(crate) fn label(input: &str, field: &str) -> Result<String> {
    let input = input.trim();
    ensure!(
        (1..=120).contains(&input.chars().count()) && !input.chars().any(char::is_control),
        "{field}需为 1–120 个字符"
    );
    Ok(input.to_owned())
}

pub(crate) fn description(input: &str) -> Result<String> {
    let input = input.trim();
    ensure!(input.chars().count() <= 1000, "描述最多 1000 个字符");
    Ok(input.to_owned())
}

fn random<const LENGTH: usize>() -> Result<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("无法获取系统随机数：{error}"))?;
    Ok(bytes)
}

pub struct PasswordDigest(String);

pub fn hash_password(password: &str) -> Result<PasswordDigest> {
    ensure!(
        (12..=128).contains(&password.chars().count()),
        "密码需为 12–128 个字符"
    );
    let salt = SaltString::encode_b64(&random::<16>()?)?;
    let hash = Argon2::default().hash_password(password.as_bytes(), &salt)?;
    Ok(PasswordDigest(hash.to_string()))
}

pub struct LoginCheck {
    credential: Option<(u64, String, String)>,
}

impl LoginCheck {
    pub fn verify(&self, password: &str) -> bool {
        if password.len() > 512 {
            return false;
        }
        let argon = Argon2::default();
        match &self.credential {
            Some((_, _, hash)) => PasswordHash::new(hash)
                .is_ok_and(|hash| argon.verify_password(password.as_bytes(), &hash).is_ok()),
            None => {
                // Run the same Argon2 work for unknown and disabled users.
                let mut unused = [0; 32];
                let _ = argon.hash_password_into(
                    password.as_bytes(),
                    b"datax-login-dummy",
                    &mut unused,
                );
                false
            }
        }
    }
}

struct Session {
    user_id: u64,
    expires: Instant,
}

#[derive(Default)]
pub struct Sessions {
    active: HashMap<String, Session>,
}

impl Sessions {
    pub fn issue(&mut self, user_id: u64) -> Result<String> {
        let now = Instant::now();
        self.active.retain(|_, session| session.expires > now);
        let sessions = self
            .active
            .iter()
            .filter(|(_, session)| session.user_id == user_id);
        if sessions.clone().count() >= 8 {
            if let Some(oldest) = sessions
                .min_by_key(|(_, session)| session.expires)
                .map(|(token, _)| token.clone())
            {
                self.active.remove(&oldest);
            }
        }
        let token: String = random::<32>()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.active.insert(
            token.clone(),
            Session {
                user_id,
                expires: now + Duration::from_secs(SESSION_SECONDS),
            },
        );
        Ok(token)
    }

    pub fn user_id(&self, token: &str) -> Option<u64> {
        self.active
            .get(token)
            .filter(|session| session.expires > Instant::now())
            .map(|session| session.user_id)
    }

    pub fn revoke(&mut self, token: &str) {
        self.active.remove(token);
    }

    pub fn revoke_user(&mut self, user_id: u64) {
        self.active.retain(|_, session| session.user_id != user_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_admin_credentials_and_invalidates_stale_login() {
        let mut access = Access::default();
        let admin = access
            .bootstrap_hashed(
                " First.Admin ",
                "管理员",
                hash_password("initial-admin-password").unwrap(),
            )
            .unwrap();
        assert_eq!(admin.username, "first.admin");
        assert_eq!(access.permissions(admin.id).len(), PERMISSIONS.len());
        assert!(access.delete_user(admin.id).is_err());
        assert!(access.delete_role(ADMIN_ROLE).is_err());
        let previous_check = access.login_check("FIRST.ADMIN");
        assert!(previous_check.verify("initial-admin-password"));
        let input = UserInput {
            username: admin.username,
            name: admin.name,
            enabled: admin.enabled,
            org_id: admin.org_id,
            role_ids: admin.role_ids,
            password: Some("next-admin-password".to_owned()),
        };
        assert!(
            access
                .update_user_hashed(
                    admin.id,
                    input,
                    Some(hash_password("next-admin-password").unwrap())
                )
                .unwrap()
                .1
        );
        assert!(access.login_valid(&previous_check).is_none());
        assert!(!access.public().to_string().contains("passwordHash"));
        let state = serde_json::to_string(&access).unwrap();
        assert!(state.contains("$argon2id$"));
        assert!(!state.contains("next-admin-password"));
    }

    #[test]
    fn organizations_allow_hierarchy_without_cycles_and_protect_references() {
        let mut access = Access::default();
        let org = |name: &str, parent_id| OrgInput {
            name: name.to_owned(),
            description: String::new(),
            parent_id,
        };
        let top = access.create_org(org("Top", None)).unwrap();
        let child = access.create_org(org("Child", Some(top.id))).unwrap();
        assert!(access.create_org(org("CHILD", Some(top.id))).is_err());
        assert!(
            access
                .update_org(top.id, org("Top", Some(child.id)))
                .is_err()
        );
        assert!(access.delete_org(top.id).is_err());
        access.delete_org(child.id).unwrap();
        access.delete_org(top.id).unwrap();
    }

    #[test]
    fn management_permissions_imply_read_for_the_same_resource() {
        let grants =
            Access::default().effective_permissions(["roles.manage", "jobs.run", "runs.stop"]);
        assert_eq!(
            grants,
            [
                "jobs.view",
                "jobs.run",
                "runs.view",
                "runs.stop",
                "roles.view",
                "roles.manage"
            ]
        );
    }

    #[test]
    fn custom_permissions_survive_old_state_upgrade_and_expand_only_builtin_grants() {
        let mut access: Access = serde_json::from_value(json!({
            "nextId": 1,
            "users": [],
            "roles": [{"id": 1, "name": "管理员", "description": "", "permissions": [], "builtin": true}],
            "organizations": [],
        }))
        .unwrap();
        let mut custom = CustomPermission {
            id: "custom.runner".into(),
            name: "运行任务".into(),
            group: "团队权限".into(),
            description: String::new(),
            grants: vec!["jobs.run".into(), "jobs.run".into()],
        };
        custom.validate().unwrap();
        access.create_custom_permission(custom.clone());
        let role = access
            .create_role(RoleInput {
                name: "运行员".into(),
                description: String::new(),
                permissions: vec![custom.id.clone()],
            })
            .unwrap();
        assert_eq!(
            access.roles_permissions(&[role.id]),
            ["jobs.view", "jobs.run"]
        );
        assert!(
            access.public()["roles"][0]["permissions"]
                .as_array()
                .unwrap()
                .contains(&json!("custom.runner"))
        );
        let mut restored: Access =
            serde_json::from_value(serde_json::to_value(access).unwrap()).unwrap();
        assert_eq!(
            restored.roles_permissions(&[role.id]),
            ["jobs.view", "jobs.run"]
        );
        assert_eq!(
            restored
                .roles_with_permission(&custom.id)
                .next()
                .unwrap()
                .id,
            role.id
        );
        custom.grants = vec!["custom.runner".into()];
        assert!(custom.validate().is_err());
        custom.grants = vec!["runs.view".into()];
        custom.validate().unwrap();
        restored.update_custom_permission(custom);
        assert_eq!(restored.roles_permissions(&[role.id]), ["runs.view"]);
    }

    #[test]
    fn sessions_are_independent_and_revocable() {
        let mut sessions = Sessions::default();
        let first = sessions.issue(10).unwrap();
        let second = sessions.issue(10).unwrap();
        let other = sessions.issue(11).unwrap();
        assert_ne!(first, second);
        assert_eq!(sessions.user_id(&first), Some(10));
        sessions.revoke(&first);
        assert_eq!(sessions.user_id(&first), None);
        assert_eq!(sessions.user_id(&second), Some(10));
        sessions.revoke_user(10);
        assert_eq!(sessions.user_id(&second), None);
        assert_eq!(sessions.user_id(&other), Some(11));
    }
}
