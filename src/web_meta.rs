use crate::db::Conn;
use crate::record::Column;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[path = "web_meta_create.rs"]
mod create;
pub(crate) use create::{CreateTableSchema, create_target_table, read_table_for_create};

#[derive(Deserialize, Serialize)]
pub(crate) struct TableDetail {
    pub(crate) name: String,
    comment: String,
}

pub(crate) fn discover_tables(conn: &mut dyn Conn, kind: &str) -> Result<Vec<TableDetail>> {
    let quote = if kind == "mysql" { '`' } else { '"' };
    // shortcut: cap remarks at 1000 characters, fetch full remarks on demand if needed.
    let sql = match kind {
        "mysql" => "SELECT TABLE_SCHEMA, TABLE_NAME, CASE WHEN TABLE_TYPE = 'VIEW' THEN '' ELSE LEFT(TABLE_COMMENT, 1000) END \
                    FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME",
        "postgresql" => "SELECT t.table_schema, t.table_name, left(pg_catalog.obj_description(c.oid, 'pg_class'), 1000) \
                         FROM information_schema.tables t JOIN pg_catalog.pg_namespace n ON n.nspname = t.table_schema \
                         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid AND c.relname = t.table_name \
                         WHERE t.table_schema NOT IN ('pg_catalog', 'information_schema') \
                         AND t.table_schema NOT LIKE 'pg_temp_%' ORDER BY 1, 2",
        "oracle" => "SELECT t.owner, t.table_name, SUBSTR(COALESCE( \
                       (SELECT MAX(m.comments) FROM ALL_MVIEW_COMMENTS m WHERE m.owner = t.owner AND m.mview_name = t.table_name), \
                       (SELECT MAX(c.comments) FROM ALL_TAB_COMMENTS c WHERE c.owner = t.owner AND c.table_name = t.table_name) \
                     ), 1, 1000) FROM ( \
                     SELECT OWNER, TABLE_NAME FROM ALL_TABLES WHERE OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') \
                     UNION SELECT OWNER, VIEW_NAME FROM ALL_VIEWS WHERE OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') \
                     ) t ORDER BY 1, 2",
        _ => bail!("不支持的数据源类型"),
    };
    let mut tables = Vec::new();
    conn.read_rows(sql, &mut |record| {
        ensure!(tables.len() < 5000, "表或字段数量超过 5000，请手动填写");
        let [Column::String(schema), Column::String(table), comment] = record.columns.as_slice()
        else {
            bail!("数据库返回的表目录格式无效");
        };
        ensure!(table.len() + schema.len() <= 1024, "数据库返回的表名过长");
        let comment = match comment {
            Column::String(comment) => comment.clone(),
            Column::Null => String::new(),
            _ => bail!("数据库返回的表备注格式无效"),
        };
        tables.push(TableDetail {
            name: format!("{}.{}", quoted(quote, schema), quoted(quote, table)),
            comment,
        });
        Ok(())
    })?;
    Ok(tables)
}

pub(crate) fn discover_columns(
    conn: &mut dyn Conn,
    kind: &str,
    table: &str,
) -> Result<Vec<String>> {
    let quote = if kind == "mysql" { '`' } else { '"' };
    let (schema, table) = table_parts(kind, table)?;
    let table = literal(kind, &table);
    let default_schema = match kind {
        "mysql" => "DATABASE()",
        "postgresql" => "current_schema()",
        "oracle" => "SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')",
        _ => bail!("不支持的数据源类型"),
    };
    let schema = schema
        .map(|name| literal(kind, &name))
        .unwrap_or_else(|| default_schema.to_owned());
    let sql = match kind {
        "mysql" => format!("SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE BINARY TABLE_SCHEMA = BINARY {schema} AND BINARY TABLE_NAME = BINARY {table} ORDER BY ORDINAL_POSITION"),
        "postgresql" => format!("SELECT column_name FROM information_schema.columns WHERE table_schema = {schema} AND table_name = {table} ORDER BY ordinal_position"),
        "oracle" => format!("SELECT COLUMN_NAME FROM ALL_TAB_COLUMNS WHERE OWNER = {schema} AND TABLE_NAME = {table} ORDER BY COLUMN_ID"),
        _ => unreachable!(),
    };
    let mut names = Vec::new();
    conn.read_rows(&sql, &mut |record| {
        ensure!(names.len() < 5000, "表或字段数量超过 5000，请手动填写");
        let name = match record.columns.as_slice() {
            [Column::String(column)] if column.len() <= 1024 => quoted(quote, column),
            _ => bail!("数据库返回的元数据格式无效"),
        };
        names.push(name);
        Ok(())
    })?;
    Ok(names)
}

pub(crate) const MAX_DATA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const MAX_COLUMNS: usize = 128;
const MAX_LIMIT: u32 = 200;
const MAX_OFFSET: u32 = 100_000;

#[derive(Serialize)]
struct DataColumn {
    name: String,
    #[serde(rename = "dataType")]
    data_type: String,
    nullable: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
}

#[derive(Deserialize)]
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
    limit: u32,
    offset: u32,
    #[serde(default)]
    expected_columns: Vec<ExpectedColumn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedColumn {
    name: String,
    data_type: String,
    nullable: bool,
}

pub(crate) fn compatible_types(source: &str, target: &str) -> bool {
    fn normalize(value: &str) -> String {
        value
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
    }
    fn integer_rank(value: &str) -> Option<u8> {
        match value {
            "tinyint" => Some(1),
            "smallint" | "int2" => Some(2),
            "mediumint" => Some(3),
            "integer" | "int" | "int4" => Some(4),
            "bigint" | "int8" => Some(5),
            _ => None,
        }
    }
    let (source, target) = (normalize(source), normalize(target));
    source == target
        || integer_rank(&source)
            .zip(integer_rank(&target))
            .is_some_and(|(source, target)| source <= target)
}

pub(crate) fn data(conn: &mut dyn Conn, kind: &str, request: &Value) -> Result<Value> {
    conn.begin_read_only()?;
    match request["operation"].as_str() {
        Some("catalog") => {
            let mut objects = Vec::new();
            conn.read_rows(&relation_sql(kind, None)?, &mut |record| {
                ensure!(objects.len() < 5000, "表或视图数量超过 5000");
                let [
                    Column::String(schema),
                    Column::String(name),
                    Column::String(kind),
                ] = record.columns.as_slice()
                else {
                    bail!("数据库返回的表和视图目录格式无效");
                };
                objects.push(json!({"schema": schema, "name": name, "kind": kind}));
                Ok(())
            })?;
            Ok(json!({"objects": objects}))
        }
        Some("columns") => {
            let schema = request["schema"].as_str().context("缺少库或模式名称")?;
            let name = request["name"].as_str().context("缺少表或视图名称")?;
            let (kind, columns) = data_columns(conn, kind, schema, name, true)?;
            Ok(json!({"kind": kind, "columns": columns}))
        }
        Some("query") => data_rows(
            conn,
            kind,
            serde_json::from_value(request["query"].clone())?,
        ),
        _ => bail!("不支持的数据查询操作"),
    }
}

fn relation_sql(kind: &str, relation: Option<(&str, &str)>) -> Result<String> {
    let (base, schema_col, name_col) = match kind {
        "mysql" => (
            "SELECT TABLE_SCHEMA, TABLE_NAME, CASE TABLE_TYPE WHEN 'VIEW' THEN 'view' ELSE 'table' END \
             FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE IN ('BASE TABLE','VIEW')",
            "TABLE_SCHEMA",
            "TABLE_NAME",
        ),
        "postgresql" => (
            "SELECT n.nspname::text, c.relname::text, CASE WHEN c.relkind IN ('v','m') THEN 'view' ELSE 'table' END \
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r','p','v','m','f') AND n.nspname NOT IN ('pg_catalog','information_schema') \
             AND left(n.nspname, 3) <> 'pg_' AND has_schema_privilege(n.oid, 'USAGE') \
             AND (has_table_privilege(c.oid, 'SELECT') OR has_any_column_privilege(c.oid, 'SELECT'))",
            "n.nspname",
            "c.relname",
        ),
        "oracle" => (
            "SELECT o.OWNER, o.OBJECT_NAME, CASE WHEN MAX(CASE WHEN o.OBJECT_TYPE IN ('VIEW','MATERIALIZED VIEW') THEN 1 ELSE 0 END) = 1 \
             THEN 'view' ELSE 'table' END FROM ALL_OBJECTS o JOIN ALL_USERS u ON u.USERNAME = o.OWNER \
             WHERE u.ORACLE_MAINTAINED = 'N' AND o.OBJECT_TYPE IN ('TABLE','VIEW','MATERIALIZED VIEW') \
             AND o.SUBOBJECT_NAME IS NULL AND o.OBJECT_NAME NOT LIKE 'BIN$%'",
            "o.OWNER",
            "o.OBJECT_NAME",
        ),
        _ => bail!("不支持的数据源类型"),
    };
    let mut sql = base.to_owned();
    if let Some((schema, name)) = relation {
        sql.push_str(&format!(
            " AND {} AND {}",
            exact(kind, schema_col, schema),
            exact(kind, name_col, name)
        ));
    }
    if kind == "oracle" {
        sql.push_str(" GROUP BY o.OWNER, o.OBJECT_NAME");
    }
    sql.push_str(" ORDER BY 1, 2");
    Ok(sql)
}

fn exact(kind: &str, column: &str, value: &str) -> String {
    let value = literal(kind, value);
    if kind == "mysql" {
        format!("BINARY {column} = BINARY {value}")
    } else {
        format!("{column} = {value}")
    }
}

fn identifier(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 1024 && !name.contains('\0'),
        "数据库标识符不合法"
    );
    Ok(())
}

fn data_columns(
    conn: &mut dyn Conn,
    kind: &str,
    schema: &str,
    name: &str,
    comments: bool,
) -> Result<(String, Vec<DataColumn>)> {
    identifier(schema)?;
    identifier(name)?;
    let mut object_kind = None;
    conn.read_rows(&relation_sql(kind, Some((schema, name)))?, &mut |record| {
        if let [_, _, Column::String(kind)] = record.columns.as_slice() {
            object_kind = Some(kind.clone());
        }
        Ok(())
    })?;
    let object_kind = object_kind.context("表或视图不存在，或当前数据源账号无法访问")?;
    let (columns, catalog, schema_col, name_col, order, comment) = match kind {
        "mysql" => (
            "COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE",
            "information_schema.COLUMNS WHERE 1 = 1",
            "TABLE_SCHEMA",
            "TABLE_NAME",
            "ORDINAL_POSITION",
            "COLUMN_COMMENT",
        ),
        "postgresql" => (
            "a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END",
            "pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE a.attnum > 0 AND NOT a.attisdropped AND has_column_privilege(c.oid, a.attnum, 'SELECT')",
            "n.nspname",
            "c.relname",
            "a.attnum",
            "left(pg_catalog.col_description(c.oid, a.attnum), 1000)",
        ),
        "oracle" => (
            "COLUMN_NAME, DATA_TYPE, NULLABLE",
            "ALL_TAB_COLUMNS WHERE 1 = 1",
            "OWNER",
            "TABLE_NAME",
            "COLUMN_ID",
            "(SELECT SUBSTR(c.COMMENTS, 1, 1000) FROM ALL_COL_COMMENTS c WHERE c.OWNER = ALL_TAB_COLUMNS.OWNER AND c.TABLE_NAME = ALL_TAB_COLUMNS.TABLE_NAME AND c.COLUMN_NAME = ALL_TAB_COLUMNS.COLUMN_NAME)",
        ),
        _ => bail!("不支持的数据源类型"),
    };
    let comment = if comments {
        format!(", {comment}")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT {columns}{comment} FROM {catalog} AND {} AND {} ORDER BY {order}",
        exact(kind, schema_col, schema),
        exact(kind, name_col, name)
    );
    let mut columns = Vec::new();
    conn.read_rows(&sql, &mut |record| {
        ensure!(columns.len() < 2000, "字段数量超过 2000");
        let [
            Column::String(name),
            Column::String(data_type),
            Column::String(nullable),
            extra @ ..,
        ] = record.columns.as_slice()
        else {
            bail!("数据库返回的字段目录格式无效");
        };
        columns.push(DataColumn {
            name: name.clone(),
            data_type: data_type.clone(),
            nullable: matches!(nullable.as_str(), "YES" | "Y"),
            description: match extra {
                [Column::String(comment)] => comment.chars().take(1000).collect(),
                _ => String::new(),
            },
        });
        Ok(())
    })?;
    Ok((object_kind, columns))
}

fn data_statement(
    kind: &str,
    query: &DataQuery,
    known: &[DataColumn],
) -> Result<(Vec<String>, String)> {
    ensure!(
        (1..=MAX_LIMIT).contains(&query.limit) && query.offset <= MAX_OFFSET,
        "查询每页最多 {MAX_LIMIT} 条，起始位置最多 {MAX_OFFSET}"
    );
    ensure!(query.filters.len() <= 32, "最多支持 32 个筛选条件");
    let present: HashSet<_> = known.iter().map(|column| column.name.as_str()).collect();
    let columns = if query.columns.is_empty() {
        known.iter().map(|column| column.name.clone()).collect()
    } else {
        query.columns.clone()
    };
    ensure!(
        (1..=MAX_COLUMNS).contains(&columns.len()),
        "请选取 1–{MAX_COLUMNS} 个字段"
    );
    let quote = if kind == "mysql" { '`' } else { '"' };
    let field = |name: &str| {
        ensure!(present.contains(name), "字段不存在或无法访问：{name}");
        Ok(quoted(quote, name))
    };
    let mut seen = HashSet::new();
    let selection = columns
        .iter()
        .map(|name| {
            ensure!(seen.insert(name), "有重复的查询字段");
            field(name)
        })
        .collect::<Result<Vec<_>>>()?;
    let schema = quoted(quote, &query.schema);
    let relation = quoted(quote, &query.name);
    let mut sql = format!("SELECT {} FROM {schema}.{relation}", selection.join(", "));
    let filters = query
        .filters
        .iter()
        .map(|(name, value)| {
            ensure!(
                value.len() <= 4096 && !value.contains('\0'),
                "筛选条件值无效"
            );
            let value = literal(kind, value);
            let value = if kind == "mysql" {
                format!("CONVERT({value} USING utf8mb4)")
            } else {
                value
            };
            Ok(format!("{} = {value}", field(name)?))
        })
        .collect::<Result<Vec<_>>>()?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters.join(" AND "));
    }
    if let Some(name) = &query.order_by {
        let direction = if query.descending { "DESC" } else { "ASC" };
        sql.push_str(&format!(" ORDER BY {} {direction}", field(name)?));
    }
    let rows = query.limit + 1;
    let offset = query.offset;
    if kind == "oracle" {
        sql.push_str(&format!(
            " OFFSET {offset} ROWS FETCH NEXT {rows} ROWS ONLY"
        ));
    } else {
        sql.push_str(&format!(" LIMIT {rows} OFFSET {offset}"));
    }
    Ok((columns, sql))
}

fn data_rows(conn: &mut dyn Conn, kind: &str, query: DataQuery) -> Result<Value> {
    let (_, known) = data_columns(conn, kind, &query.schema, &query.name, false)?;
    for expected in &query.expected_columns {
        let actual = known.iter().find(|field| field.name == expected.name);
        ensure!(
            actual.is_some_and(
                |field| compatible_types(&field.data_type, &expected.data_type)
                    && (!field.nullable || expected.nullable)
            ),
            "来源字段「{}」的结构已变更，请重新配置标准映射",
            expected.name
        );
    }
    let (columns, sql) = data_statement(kind, &query, &known)?;
    let mut rows = Vec::new();
    let mut bytes_remaining = MAX_DATA_RESPONSE_BYTES - 16 * 1024;
    let mut has_more = false;
    conn.read_rows(&sql, &mut |record| {
        if rows.len() == query.limit as usize {
            has_more = true;
            return Ok(());
        }
        ensure!(
            record.columns.len() == columns.len(),
            "查询结果字段数量与定义不一致"
        );
        ensure!(
            record.byte_size() <= bytes_remaining,
            "查询结果过大，请减少字段或每页行数"
        );
        let values = record
            .columns
            .into_iter()
            .map(data_value)
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&values)?.len() + 1;
        bytes_remaining = bytes_remaining
            .checked_sub(bytes)
            .context("查询结果过大，请减少字段或每页行数")?;
        rows.push(values);
        Ok(())
    })?;
    Ok(json!({"columns": columns, "rows": rows, "hasMore": has_more}))
}

fn data_value(value: Column) -> Value {
    match value {
        Column::Null => Value::Null,
        Column::Long(value) if value.unsigned_abs() < (1_u64 << 53) => json!(value),
        Column::Double(value) if value.is_finite() => json!(value),
        Column::Bool(value) => json!(value),
        Column::Bytes(value) => Value::String(format!("0x{}", hex(&value))),
        other => Value::String(other.as_string()),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    const DIGITS: &[u8] = b"0123456789abcdef";
    for &byte in bytes {
        result.push(DIGITS[(byte >> 4) as usize] as char);
        result.push(DIGITS[(byte & 15) as usize] as char);
    }
    result
}

fn quoted(quote: char, name: &str) -> String {
    let inner = name.replace(quote, &format!("{quote}{quote}"));
    format!("{quote}{inner}{quote}")
}

fn literal(kind: &str, name: &str) -> String {
    match kind {
        "mysql" => {
            let hex = hex(name.as_bytes());
            format!("X'{hex}'")
        }
        "postgresql" => format!("E'{}'", name.replace('\\', "\\\\").replace('\'', "''")),
        _ => format!("'{}'", name.replace('\'', "''")),
    }
}

fn table_parts(kind: &str, input: &str) -> Result<(Option<String>, String)> {
    let quote = if kind == "mysql" { '`' } else { '"' };
    let mut chars = input.trim().chars().peekable();
    let mut names = Vec::new();
    loop {
        let name = if chars.next_if_eq(&quote).is_some() {
            let mut name = String::new();
            loop {
                match chars.next().context("表名引号未闭合")? {
                    ch if ch != quote => name.push(ch),
                    ch if chars.next_if_eq(&quote).is_some() => name.push(ch),
                    _ => break,
                }
            }
            name
        } else {
            let mut name = String::new();
            while let Some(ch) = chars.next_if(|ch| ch.is_alphanumeric() || "_$#".contains(*ch)) {
                name.push(ch);
            }
            match kind {
                "postgresql" => name.to_ascii_lowercase(),
                "oracle" => name.to_ascii_uppercase(),
                _ => name,
            }
        };
        ensure!(!name.is_empty() && !name.contains('\0'), "表名无效");
        names.push(name);
        match chars.next() {
            None => break,
            Some('.') if names.len() == 1 => {}
            _ => bail!("请填写表名或 schema.table"),
        }
    }
    let table = names.pop().context("缺少表名")?;
    Ok((names.pop(), table))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Record;

    #[test]
    fn reads_qualified_identifiers_and_escapes_catalog_literals() {
        assert_eq!(
            table_parts("postgresql", r#"Report."order.""item""#).unwrap(),
            (Some("report".into()), "order.\"item".into()),
        );
        assert_eq!(
            table_parts("mysql", "`inventory`.`year.2026`").unwrap(),
            (Some("inventory".into()), "year.2026".into()),
        );
        assert_eq!(
            table_parts("oracle", "stock").unwrap(),
            (None, "STOCK".into())
        );
        assert!(table_parts("postgresql", "table; DROP TABLE copy").is_err());
        assert_eq!(literal("postgresql", r"a'\b"), r"E'a''\\b'");
        assert_eq!(literal("mysql", "'"), "X'27'");
    }

    #[test]
    fn generated_data_queries_only_use_known_fields_and_escaped_values() {
        let known = ["name", "date`\""]
            .into_iter()
            .map(|name| DataColumn {
                name: name.to_owned(),
                data_type: "TEXT".into(),
                nullable: true,
                description: String::new(),
            })
            .collect::<Vec<_>>();
        let mut input: DataQuery = serde_json::from_value(json!({
            "schema": "sales",
            "name": "day`\"",
            "columns": ["date`\""],
            "filters": {"name": "' OR '1'='1"},
            "orderBy": "date`\"",
            "descending": true,
            "limit": 25,
            "offset": 10,
        }))
        .unwrap();
        let (columns, sql) = data_statement("postgresql", &input, &known).unwrap();
        assert_eq!(columns, ["date`\""]);
        assert_eq!(
            sql,
            "SELECT \"date`\"\"\" FROM \"sales\".\"day`\"\"\" WHERE \"name\" = E''' OR ''1''=''1' ORDER BY \"date`\"\"\" DESC LIMIT 26 OFFSET 10"
        );
        let (_, sql) = data_statement("mysql", &input, &known).unwrap();
        assert_eq!(
            sql,
            "SELECT `date``\"` FROM `sales`.`day``\"` WHERE `name` = CONVERT(X'27204f52202731273d2731' USING utf8mb4) ORDER BY `date``\"` DESC LIMIT 26 OFFSET 10"
        );
        let (_, sql) = data_statement("oracle", &input, &known).unwrap();
        assert!(sql.contains("OFFSET 10 ROWS FETCH NEXT 26 ROWS ONLY"));
        input.order_by = Some("name DESC".into());
        assert!(data_statement("postgresql", &input, &known).is_err());
        input.order_by = None;
        input.limit = 201;
        assert!(data_statement("postgresql", &input, &known).is_err());
    }

    #[test]
    fn data_json_preserves_numeric_precision_and_binary() {
        assert_eq!(data_value(Column::Null), Value::Null);
        assert_eq!(data_value(Column::Long(18)), json!(18));
        assert_eq!(
            data_value(Column::Long(i64::MIN)),
            json!("-9223372036854775808")
        );
        assert_eq!(
            data_value(Column::Decimal("1.00000000000000004".into())),
            json!("1.00000000000000004")
        );
        assert_eq!(
            data_value(Column::Bytes(vec![0, 255, 20])),
            json!("0x00ff14")
        );
        assert_eq!(data_value(Column::Double(f64::NAN)), json!("NaN"));
    }

    #[test]
    fn oracle_data_uses_the_requested_application_owner_and_read_only_transaction() {
        use std::collections::VecDeque;

        #[derive(Default)]
        struct OracleFixture {
            select: VecDeque<(&'static str, Vec<Record>)>,
            read_only: bool,
        }

        impl Conn for OracleFixture {
            fn begin_read_only(&mut self) -> Result<()> {
                self.read_only = true;
                Ok(())
            }

            fn query(&mut self, sql: &str) -> Result<Vec<Record>> {
                assert!(self.read_only);
                let (expected, rows) = self.select.pop_front().context("unexpected query")?;
                assert!(sql.contains(expected), "expected {expected} in {sql}");
                Ok(rows)
            }

            fn execute(&mut self, _: &str) -> Result<()> {
                bail!("unexpected write")
            }

            fn insert_batch(&mut self, _: &str, _: &[String], _: &[Record]) -> Result<usize> {
                bail!("unexpected write")
            }
        }

        let view = || {
            vec![Record::new(
                ["SALES", "QUOTED_VIEW", "view"]
                    .map(|part| Column::String(part.into()))
                    .into(),
            )]
        };
        let columns = || {
            vec![Record::new(
                ["AMOUNT", "NUMBER", "Y"]
                    .map(|part| Column::String(part.into()))
                    .into(),
            )]
        };
        let mut fixture = OracleFixture {
            select: [
                ("u.ORACLE_MAINTAINED = 'N'", view()),
                ("o.OWNER = 'SALES' AND o.OBJECT_NAME = 'QUOTED_VIEW'", view()),
                ("FROM ALL_TAB_COLUMNS WHERE 1 = 1 AND OWNER = 'SALES'", columns()),
                ("o.OWNER = 'SALES' AND o.OBJECT_NAME = 'QUOTED_VIEW'", view()),
                ("FROM ALL_TAB_COLUMNS WHERE 1 = 1 AND OWNER = 'SALES'", columns()),
                (
                    r#"SELECT "AMOUNT" FROM "SALES"."QUOTED_VIEW" ORDER BY "AMOUNT" ASC OFFSET 4 ROWS FETCH NEXT 2 ROWS ONLY"#,
                    vec![
                        Record::new(vec![Column::Decimal("12345678901234567890.987".into())]),
                        Record::new(vec![Column::Null]),
                    ],
                ),
                ("o.OWNER = 'sales' AND o.OBJECT_NAME = 'QUOTED_VIEW'", vec![]),
                ("FROM ALL_TAB_COMMENTS", vec![
                    Record::new(vec![
                        Column::String("SALES".into()),
                        Column::String("DAILY".into()),
                        Column::String("每日销售汇总".into()),
                    ]),
                    Record::new(vec![
                        Column::String("SALES".into()),
                        Column::String("QUOTED_VIEW".into()),
                        Column::Null,
                    ]),
                ]),
            ].into(),
            ..OracleFixture::default()
        };

        assert_eq!(
            data(&mut fixture, "oracle", &json!({"operation": "catalog"})).unwrap(),
            json!({"objects": [{"schema": "SALES", "name": "QUOTED_VIEW", "kind": "view"}]})
        );
        let column_request =
            json!({"operation": "columns", "schema": "SALES", "name": "QUOTED_VIEW"});
        assert_eq!(
            data(&mut fixture, "oracle", &column_request).unwrap(),
            json!({"kind": "view", "columns": [{"name": "AMOUNT", "dataType": "NUMBER", "nullable": true}]})
        );
        let query = json!({"operation": "query", "query": {
            "schema": "SALES", "name": "QUOTED_VIEW", "orderBy": "AMOUNT", "limit": 1, "offset": 4,
        }});
        assert_eq!(
            data(&mut fixture, "oracle", &query).unwrap(),
            json!({"columns": ["AMOUNT"], "rows": [["12345678901234567890.987"]], "hasMore": true})
        );
        let wrong_owner = json!({"operation": "columns", "schema": "sales", "name": "QUOTED_VIEW"});
        assert!(data(&mut fixture, "oracle", &wrong_owner).is_err());
        assert_eq!(
            json!(discover_tables(&mut fixture, "oracle").unwrap()),
            json!([
                {"name": r#""SALES"."DAILY""#, "comment": "每日销售汇总"},
                {"name": r#""SALES"."QUOTED_VIEW""#, "comment": ""}
            ])
        );
        assert!(fixture.select.is_empty());
    }
}
