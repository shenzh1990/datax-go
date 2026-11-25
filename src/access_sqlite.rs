use super::{Access, CustomPermission, Org, Role, User, UserPublic};
use anyhow::Result;
use rusqlite::{Connection, Row, Transaction, params};
use std::collections::HashMap;
use std::hash::Hash;

impl Access {
    pub(crate) fn create_tables(db: &Connection) -> Result<()> {
        db.execute_batch(
            "CREATE TABLE organizations (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                parent_id INTEGER REFERENCES organizations(id) DEFERRABLE INITIALLY DEFERRED,
                description TEXT NOT NULL
            );
            CREATE TABLE users (
                id INTEGER PRIMARY KEY,
                username TEXT UNIQUE NOT NULL,
                name TEXT NOT NULL,
                enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                org_id INTEGER REFERENCES organizations(id) DEFERRABLE INITIALLY DEFERRED,
                password_hash TEXT NOT NULL
            );
            CREATE TABLE roles (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT NOT NULL,
                builtin INTEGER NOT NULL CHECK (builtin IN (0, 1))
            );
            CREATE TABLE user_roles (
                user_id INTEGER NOT NULL REFERENCES users(id) DEFERRABLE INITIALLY DEFERRED,
                role_id INTEGER NOT NULL REFERENCES roles(id) DEFERRABLE INITIALLY DEFERRED,
                position INTEGER NOT NULL,
                PRIMARY KEY (user_id, role_id),
                UNIQUE (user_id, position)
            );
            CREATE TABLE custom_permissions (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                permission_group TEXT NOT NULL,
                description TEXT NOT NULL,
                position INTEGER UNIQUE NOT NULL
            );
            CREATE TABLE role_permissions (
                role_id INTEGER NOT NULL REFERENCES roles(id) DEFERRABLE INITIALLY DEFERRED,
                permission_id TEXT NOT NULL,
                position INTEGER NOT NULL,
                PRIMARY KEY (role_id, permission_id),
                UNIQUE (role_id, position)
            );
            CREATE TABLE custom_permission_grants (
                permission_id TEXT NOT NULL REFERENCES custom_permissions(id) DEFERRABLE INITIALLY DEFERRED,
                grant_id TEXT NOT NULL,
                position INTEGER NOT NULL,
                PRIMARY KEY (permission_id, grant_id),
                UNIQUE (permission_id, position)
            );",
        )?;
        Ok(())
    }

    pub(crate) fn next_id(&self) -> u64 {
        self.next_id
    }

    pub(crate) fn load(db: &Connection, next_id: u64) -> Result<Self> {
        let mut user_roles = load_links::<u64, u64>(
            db,
            "SELECT user_id, role_id FROM user_roles ORDER BY user_id, position",
        )?;
        let mut role_permissions = load_links::<u64, String>(
            db,
            "SELECT role_id, permission_id FROM role_permissions ORDER BY role_id, position",
        )?;
        let mut permission_grants = load_links::<String, String>(
            db,
            "SELECT permission_id, grant_id FROM custom_permission_grants ORDER BY permission_id, position",
        )?;
        Ok(Self {
            next_id,
            organizations: load_rows(
                db,
                "SELECT id, name, parent_id, description FROM organizations ORDER BY id",
                |row| {
                    Ok(Org {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        parent_id: row.get(2)?,
                        description: row.get(3)?,
                    })
                },
            )?,
            users: load_rows(
                db,
                "SELECT id, username, name, enabled, org_id, password_hash FROM users ORDER BY id",
                |row| {
                    let id = row.get(0)?;
                    Ok(User {
                        public: UserPublic {
                            id,
                            username: row.get(1)?,
                            name: row.get(2)?,
                            enabled: row.get(3)?,
                            org_id: row.get(4)?,
                            role_ids: user_roles.remove(&id).unwrap_or_default(),
                        },
                        password_hash: row.get(5)?,
                    })
                },
            )?,
            roles: load_rows(
                db,
                "SELECT id, name, description, builtin FROM roles ORDER BY id",
                |row| {
                    let id = row.get(0)?;
                    Ok(Role {
                        id,
                        name: row.get(1)?,
                        description: row.get(2)?,
                        permissions: role_permissions.remove(&id).unwrap_or_default(),
                        builtin: row.get(3)?,
                    })
                },
            )?,
            custom_permissions: load_rows(
                db,
                "SELECT id, name, permission_group, description FROM custom_permissions ORDER BY position",
                |row| {
                    let id: String = row.get(0)?;
                    let grants = permission_grants.remove(&id).unwrap_or_default();
                    Ok(CustomPermission {
                        id,
                        name: row.get(1)?,
                        group: row.get(2)?,
                        description: row.get(3)?,
                        grants,
                    })
                },
            )?,
        })
    }

    pub(crate) fn save(&self, db: &Transaction<'_>, previous: Option<&Self>) -> Result<()> {
        if previous.is_none_or(|old| old.organizations != self.organizations) {
            db.execute("DELETE FROM organizations", [])?;
            let mut insert = db.prepare_cached(
                "INSERT INTO organizations (id, name, parent_id, description) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for org in &self.organizations {
                insert.execute(params![org.id, org.name, org.parent_id, org.description])?;
            }
        }
        if previous.is_none_or(|old| old.roles != self.roles) {
            db.execute_batch("DELETE FROM role_permissions; DELETE FROM roles;")?;
            let mut insert = db.prepare_cached(
                "INSERT INTO roles (id, name, description, builtin) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut grant = db.prepare_cached(
                "INSERT INTO role_permissions (role_id, permission_id, position) VALUES (?1, ?2, ?3)",
            )?;
            for role in &self.roles {
                insert.execute(params![role.id, role.name, role.description, role.builtin])?;
                for (position, permission) in role.permissions.iter().enumerate() {
                    grant.execute(params![role.id, permission, position])?;
                }
            }
        }
        if previous.is_none_or(|old| old.users != self.users) {
            db.execute_batch("DELETE FROM user_roles; DELETE FROM users;")?;
            let mut insert = db.prepare_cached(
                "INSERT INTO users (id, username, name, enabled, org_id, password_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut role = db.prepare_cached(
                "INSERT INTO user_roles (user_id, role_id, position) VALUES (?1, ?2, ?3)",
            )?;
            for user in &self.users {
                let data = &user.public;
                insert.execute(params![
                    data.id,
                    data.username,
                    data.name,
                    data.enabled,
                    data.org_id,
                    user.password_hash,
                ])?;
                for (position, id) in data.role_ids.iter().enumerate() {
                    role.execute(params![data.id, id, position])?;
                }
            }
        }
        if previous.is_none_or(|old| old.custom_permissions != self.custom_permissions) {
            db.execute_batch(
                "DELETE FROM custom_permission_grants; DELETE FROM custom_permissions;",
            )?;
            let mut insert = db.prepare_cached(
                "INSERT INTO custom_permissions (id, name, permission_group, description, position)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut grant = db.prepare_cached(
                "INSERT INTO custom_permission_grants (permission_id, grant_id, position)
                 VALUES (?1, ?2, ?3)",
            )?;
            for (position, permission) in self.custom_permissions.iter().enumerate() {
                insert.execute(params![
                    permission.id,
                    permission.name,
                    permission.group,
                    permission.description,
                    position,
                ])?;
                for (position, id) in permission.grants.iter().enumerate() {
                    grant.execute(params![permission.id, id, position])?;
                }
            }
        }
        Ok(())
    }
}

fn load_rows<T>(
    db: &Connection,
    sql: &str,
    parse: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = db.prepare(sql)?;
    Ok(statement
        .query_map([], parse)?
        .collect::<rusqlite::Result<_>>()?)
}

fn load_links<K, V>(db: &Connection, sql: &str) -> Result<HashMap<K, Vec<V>>>
where
    K: rusqlite::types::FromSql + Eq + Hash,
    V: rusqlite::types::FromSql,
{
    let mut links: HashMap<K, Vec<V>> = HashMap::new();
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        links.entry(row.get(0)?).or_default().push(row.get(1)?);
    }
    Ok(links)
}
