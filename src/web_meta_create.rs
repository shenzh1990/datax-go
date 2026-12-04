use super::{exact, identifier, quoted, table_parts};
use crate::db::Conn;
use crate::record::Column;
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};

#[derive(Deserialize, Serialize)]
pub(crate) struct CreateTableSchema {
    kind: String,
    owner: String,
    table: String,
    columns: Vec<CreateColumn>,
}

#[derive(Deserialize, Serialize)]
struct CreateColumn {
    name: String,
    data_type: String,
    nullable: bool,
}

pub(crate) fn read_table_for_create(
    conn: &mut dyn Conn,
    kind: &str,
    table: &str,
    selected: &[String],
) -> Result<CreateTableSchema> {
    let (schema, table) = table_parts(kind, table)?;
    let owner = |column, default| {
        schema.as_deref().map_or_else(
            || String::from(default),
            |schema| exact(kind, column, schema),
        )
    };
    let sql = match kind {
        "mysql" => format!(
            "SELECT TABLE_SCHEMA, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE FROM information_schema.COLUMNS \
             WHERE {} AND {} ORDER BY ORDINAL_POSITION",
            owner("TABLE_SCHEMA", "TABLE_SCHEMA = DATABASE()"),
            exact(kind, "TABLE_NAME", &table)
        ),
        "postgresql" => format!(
            "SELECT n.nspname::text, a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod), \
             CASE WHEN a.attnotnull THEN 'NO' ELSE 'YES' END \
             FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r','p','v','m','f') \
             AND has_column_privilege(c.oid, a.attnum, 'SELECT') AND {} AND {} ORDER BY a.attnum",
            owner("n.nspname", "pg_catalog.pg_table_is_visible(c.oid)"),
            exact(kind, "c.relname", &table)
        ),
        "oracle" => format!(
            "SELECT OWNER, COLUMN_NAME, CASE \
               WHEN DATA_TYPE IN ('CHAR','VARCHAR2') AND CHAR_USED = 'C' \
                 THEN DATA_TYPE || '(' || CHAR_LENGTH || ' CHAR)' \
               WHEN DATA_TYPE IN ('CHAR','VARCHAR2') THEN DATA_TYPE || '(' || DATA_LENGTH || ' BYTE)' \
               WHEN DATA_TYPE IN ('NCHAR','NVARCHAR2') THEN DATA_TYPE || '(' || CHAR_LENGTH || ')' \
               WHEN DATA_TYPE = 'RAW' THEN DATA_TYPE || '(' || DATA_LENGTH || ')' \
               WHEN DATA_TYPE = 'NUMBER' AND DATA_PRECISION IS NOT NULL \
                 THEN DATA_TYPE || '(' || DATA_PRECISION || ',' || NVL(DATA_SCALE, 0) || ')' \
               WHEN DATA_TYPE = 'FLOAT' AND DATA_PRECISION IS NOT NULL \
                 THEN DATA_TYPE || '(' || DATA_PRECISION || ')' \
               WHEN DATA_TYPE = 'NUMBER' AND DATA_SCALE IS NOT NULL \
                 THEN DATA_TYPE || '(*,' || DATA_SCALE || ')' \
               ELSE DATA_TYPE END, NULLABLE \
             FROM ALL_TAB_COLUMNS WHERE {} AND {} ORDER BY COLUMN_ID",
            owner("OWNER", "OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')"),
            exact(kind, "TABLE_NAME", &table)
        ),
        _ => bail!("不支持的数据源类型"),
    };
    let mut resolved_owner = None;
    let mut columns = Vec::new();
    conn.begin_read_only()?;
    conn.read_rows(&sql, &mut |row| {
        ensure!(columns.len() < 2000, "字段数量超过 2000");
        let [
            Column::String(owner),
            Column::String(name),
            Column::String(data_type),
            Column::String(nullable),
        ] = row.columns.as_slice()
        else {
            bail!("数据库返回的字段目录格式无效");
        };
        ensure!(
            resolved_owner.get_or_insert_with(|| owner.clone()) == owner,
            "数据库返回了多个读取表"
        );
        columns.push(CreateColumn {
            name: name.clone(),
            data_type: data_type.clone(),
            nullable: matches!(nullable.as_str(), "YES" | "Y"),
        });
        Ok(())
    })?;
    let owner = resolved_owner.context("读取表不存在，或当前数据源账号无法读取该表的字段")?;
    if !selected.is_empty() && selected != ["*"] {
        let column_key = |name: &str| {
            if kind == "mysql" {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            }
        };
        let mut known: HashMap<_, _> = columns
            .into_iter()
            .map(|column| (column_key(&column.name), column))
            .collect();
        columns = selected
            .iter()
            .map(|field| {
                let (qualifier, field_name) = table_parts(kind, field)?;
                ensure!(qualifier.is_none(), "建表仅支持直接选择读取表字段");
                known
                    .remove(&column_key(&field_name))
                    .with_context(|| format!("读取字段不存在或重复：{field}"))
            })
            .collect::<Result<_>>()?;
    }
    Ok(CreateTableSchema {
        kind: kind.to_owned(),
        owner,
        table,
        columns,
    })
}

pub(crate) fn create_target_table(
    conn: &mut dyn Conn,
    kind: &str,
    target_table: &str,
    schema: CreateTableSchema,
) -> Result<Value> {
    let (owner, table) = if target_table.trim().is_empty() {
        (None, schema.table.clone())
    } else {
        table_parts(kind, target_table)?
    };
    let table = match owner {
        Some(owner) => format!(
            "{}.{}",
            target_identifier(kind, &owner)?,
            target_identifier(kind, &table)?
        ),
        None => target_identifier(kind, &table)?,
    };
    let source_quote = if schema.kind == "mysql" { '`' } else { '"' };
    let source_table = format!(
        "{}.{}",
        quoted(source_quote, &schema.owner),
        quoted(source_quote, &schema.table)
    );
    let mut target_columns = Vec::with_capacity(schema.columns.len());
    let mut definitions = Vec::with_capacity(schema.columns.len());
    for column in &schema.columns {
        let field = target_identifier(kind, &column.name)?;
        let data_type = target_type(&schema.kind, kind, &column.data_type)
            .with_context(|| format!("无法创建字段 {}（{}）", column.name, column.data_type))?;
        let nullability = if column.nullable { "" } else { " NOT NULL" };
        definitions.push(format!("{field} {data_type}{nullability}"));
        target_columns.push(field);
    }
    ensure!(!definitions.is_empty(), "读取表没有可复制的字段");
    conn.execute(&format!(
        "CREATE TABLE {table} ({})",
        definitions.join(", ")
    ))?;
    let source_columns: Vec<_> = schema
        .columns
        .iter()
        .map(|column| quoted(source_quote, &column.name))
        .collect();
    Ok(
        json!({"table": table, "columns": target_columns, "sourceTable": source_table, "sourceColumns": source_columns}),
    )
}

fn target_identifier(kind: &str, name: &str) -> Result<String> {
    identifier(name)?;
    let valid = match kind {
        "mysql" => name.chars().count() <= 64 && !name.ends_with(' '),
        "postgresql" => name.len() <= 63,
        "oracle" => name.len() <= 128 && !name.contains('"') && name != "ROWID",
        _ => false,
    };
    ensure!(valid, "标识符不符合写入端要求：{name}");
    Ok(quoted(if kind == "mysql" { '`' } else { '"' }, name))
}

fn target_type(source: &str, target: &str, definition: &str) -> Result<String> {
    static TYPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([a-z][a-z0-9_]*(?: [a-z]+)*?)(?:\((\*|[0-9]+)(?:,(-?[0-9]+))?(?: (char|byte))?\))?(?: (unsigned|unsigned zerofill|with time zone|without time zone|with local time zone))?\z").unwrap()
    });
    let definition = definition.to_ascii_lowercase().replace(", ", ",");
    let parts = TYPE.captures(&definition).context("暂不支持此字段类型")?;
    let base = &parts[1];
    let size = parts.get(2).map(|size| size.as_str());
    let length = size.and_then(|size| size.parse::<u32>().ok());
    let scale = parts
        .get(3)
        .and_then(|scale| scale.as_str().parse::<i32>().ok());
    let qualifier = parts.get(5).map_or("", |suffix| suffix.as_str());
    let unsigned = qualifier.starts_with("unsigned");

    if source == target {
        let supported = match source {
            "mysql" => matches!(
                base,
                "tinyint"
                    | "smallint"
                    | "mediumint"
                    | "int"
                    | "bigint"
                    | "bit"
                    | "decimal"
                    | "float"
                    | "double"
                    | "char"
                    | "varchar"
                    | "tinytext"
                    | "text"
                    | "mediumtext"
                    | "longtext"
                    | "binary"
                    | "varbinary"
                    | "tinyblob"
                    | "blob"
                    | "mediumblob"
                    | "longblob"
                    | "date"
                    | "datetime"
                    | "timestamp"
                    | "time"
                    | "year"
                    | "json"
            ),
            "postgresql" => matches!(
                base,
                "smallint"
                    | "integer"
                    | "bigint"
                    | "boolean"
                    | "numeric"
                    | "real"
                    | "double precision"
                    | "character"
                    | "character varying"
                    | "text"
                    | "bytea"
                    | "date"
                    | "timestamp"
                    | "timestamp with time zone"
                    | "timestamp without time zone"
                    | "time"
                    | "time with time zone"
                    | "time without time zone"
                    | "uuid"
                    | "json"
                    | "jsonb"
            ),
            "oracle" => matches!(
                base,
                "number"
                    | "float"
                    | "binary_float"
                    | "binary_double"
                    | "char"
                    | "varchar2"
                    | "nchar"
                    | "nvarchar2"
                    | "raw"
                    | "clob"
                    | "nclob"
                    | "blob"
                    | "date"
                    | "timestamp"
                    | "timestamp with time zone"
                    | "timestamp with local time zone"
            ),
            _ => false,
        };
        ensure!(supported, "暂不支持此字段类型");
        return Ok(format!(
            "{}{}",
            if source == "postgresql" {
                "pg_catalog."
            } else {
                ""
            },
            if source == "postgresql" {
                match base {
                    "smallint" => "int2".to_owned(),
                    "integer" => "int4".to_owned(),
                    "bigint" => "int8".to_owned(),
                    "boolean" => "bool".to_owned(),
                    "real" => "float4".to_owned(),
                    "double precision" => "float8".to_owned(),
                    "character" | "character varying" => format!(
                        "{}{}",
                        if base == "character" {
                            "bpchar"
                        } else {
                            "varchar"
                        },
                        length.map_or_else(String::new, |length| format!("({length})"))
                    ),
                    // These names use special PostgreSQL type syntax and resolve to built-ins.
                    "timestamp"
                    | "timestamp with time zone"
                    | "timestamp without time zone"
                    | "time"
                    | "time with time zone"
                    | "time without time zone" => return Ok(definition),
                    _ => definition,
                }
            } else {
                definition
            },
        ));
    }

    // shortcut: only map common scalar types, add explicit rules when a new type is needed.
    let precision = length.unwrap_or(6);
    let with_zone = qualifier == "with time zone" || base.ends_with(" with time zone");
    let local_zone = qualifier == "with local time zone" || base.ends_with(" with local time zone");
    let result = match base {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" => {
            let (mut width, digits) = match base {
                "tinyint" => (1, 3),
                "smallint" => (2, 5),
                "mediumint" => (3, 8),
                "bigint" => (8, if unsigned { 20 } else { 19 }),
                _ => (4, 10),
            };
            width += u32::from(unsigned);
            match target {
                "oracle" => format!("NUMBER({digits})"),
                "mysql" => base.to_owned(),
                _ => match width {
                    1..=2 => "SMALLINT".into(),
                    3..=4 => "INTEGER".into(),
                    5..=8 => "BIGINT".into(),
                    _ => "NUMERIC(20,0)".into(),
                },
            }
        }
        "boolean" => match target {
            "oracle" => "NUMBER(1)".into(),
            _ => "BOOLEAN".into(),
        },
        "numeric" | "decimal" | "number" => {
            let precision = length.or_else(|| size.filter(|size| *size == "*").map(|_| 38));
            let scale = scale.unwrap_or(0);
            match (target, precision) {
                ("postgresql", None) => "NUMERIC".into(),
                ("postgresql", Some(precision)) => format!("NUMERIC({precision},{scale})"),
                ("oracle", None) => bail!("不定精度数值无法安全转换为 Oracle NUMBER"),
                ("oracle", Some(precision)) if precision <= 38 && (-84..=127).contains(&scale) => {
                    format!("NUMBER({precision},{scale})")
                }
                ("mysql", Some(precision))
                    if precision <= 65
                        && (0..=30).contains(&scale)
                        && scale as u32 <= precision =>
                {
                    format!("DECIMAL({precision},{scale})")
                }
                _ => bail!("写入端无法保留数值精度"),
            }
        }
        "float" | "real" | "double" | "double precision" | "binary_float" | "binary_double" => {
            ensure!(
                source != "oracle" || base != "float",
                "Oracle FLOAT 需要手动选择等效类型"
            );
            let single =
                matches!(base, "float" | "real" | "binary_float") && length.unwrap_or(24) <= 24;
            match (target, single) {
                ("oracle", true) => "BINARY_FLOAT",
                ("oracle", false) => "BINARY_DOUBLE",
                ("mysql", true) => "FLOAT",
                ("mysql", false) => "DOUBLE",
                (_, true) => "REAL",
                (_, false) => "DOUBLE PRECISION",
            }
            .into()
        }
        "char" | "nchar" | "character" | "varchar" | "varchar2" | "nvarchar2"
        | "character varying" | "tinytext" | "text" | "mediumtext" | "longtext" | "clob"
        | "nclob" => {
            let fixed = matches!(base, "char" | "nchar" | "character");
            match (target, length) {
                ("oracle", Some(length @ 1..=500)) if fixed => format!("CHAR({length} CHAR)"),
                ("oracle", Some(length @ 1..=1000)) if !fixed => format!("VARCHAR2({length} CHAR)"),
                ("oracle", _) if !fixed => "CLOB".into(),
                ("mysql", Some(length @ 1..=255)) if fixed => format!("CHAR({length})"),
                ("mysql", Some(length @ 1..=16_383)) if !fixed => format!("VARCHAR({length})"),
                ("mysql", _) if !fixed => "LONGTEXT".into(),
                ("postgresql", Some(length)) if fixed => format!("CHARACTER({length})"),
                ("postgresql", Some(length)) => format!("VARCHAR({length})"),
                ("postgresql", None) if !fixed => "TEXT".into(),
                _ => bail!("写入端无法保留定长字符字段"),
            }
        }
        "binary" | "varbinary" | "raw" | "tinyblob" | "blob" | "mediumblob" | "longblob"
        | "bytea" => match (target, length) {
            ("oracle", Some(length @ 1..=2000)) => format!("RAW({length})"),
            ("oracle", _) => "BLOB".into(),
            ("mysql", Some(length)) => format!("VARBINARY({length})"),
            ("mysql", None) => "LONGBLOB".into(),
            _ => "BYTEA".into(),
        },
        "date" => match (source, target) {
            ("oracle", "mysql") => "DATETIME(0)".into(),
            ("oracle", _) => "TIMESTAMP(0)".into(),
            _ => "DATE".into(),
        },
        "datetime"
        | "timestamp"
        | "timestamp with time zone"
        | "timestamp without time zone"
        | "timestamp with local time zone" => {
            let precision = if source == "mysql" {
                length.unwrap_or(0)
            } else {
                precision
            };
            match target {
                "oracle" if !local_zone => format!(
                    "TIMESTAMP({precision}){}",
                    if with_zone { " WITH TIME ZONE" } else { "" }
                ),
                "mysql" if !with_zone && !local_zone && precision <= 6 => {
                    format!("DATETIME({precision})")
                }
                "postgresql" if !local_zone && precision <= 6 => format!(
                    "TIMESTAMP({precision}){}",
                    if with_zone { " WITH TIME ZONE" } else { "" }
                ),
                _ => bail!("写入端无法保留时间精度或时区"),
            }
        }
        "time" | "time without time zone"
            if source == "postgresql" && target == "mysql" && !with_zone =>
        {
            format!("TIME({precision})")
        }
        "uuid" => match target {
            "oracle" => "VARCHAR2(36 CHAR)".into(),
            _ => "CHAR(36)".into(),
        },
        "json" | "jsonb" if source == "postgresql" => match target {
            "oracle" => "CLOB".into(),
            "mysql" => "JSON".into(),
            _ => unreachable!(),
        },
        _ => bail!("暂不支持此字段类型"),
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Record;

    #[derive(Default)]
    struct Fixture {
        read_only: bool,
        queries: Vec<String>,
        rows: Vec<Record>,
        statements: Vec<String>,
    }

    impl Conn for Fixture {
        fn begin_read_only(&mut self) -> Result<()> {
            self.read_only = true;
            Ok(())
        }

        fn query(&mut self, sql: &str) -> Result<Vec<Record>> {
            assert!(self.read_only);
            self.queries.push(sql.to_owned());
            Ok(std::mem::take(&mut self.rows))
        }

        fn execute(&mut self, sql: &str) -> Result<()> {
            assert!(!self.read_only);
            self.statements.push(sql.to_owned());
            Ok(())
        }

        fn insert_batch(&mut self, _: &str, _: &[String], _: &[Record]) -> Result<usize> {
            unreachable!();
        }
    }

    #[test]
    fn creates_selected_columns_in_mapping_order_with_target_quotes() {
        let mut source = Fixture {
            rows: [
                ["source", "key`", "bigint unsigned", "NO"],
                ["source", "Amount", "decimal(12,2)", "YES"],
                ["source", "other", "json", "YES"],
            ]
            .into_iter()
            .map(|fields| Record::new(fields.map(|field| Column::String(field.into())).into()))
            .collect(),
            ..Default::default()
        };
        let schema = read_table_for_create(
            &mut source,
            "mysql",
            "`source`.`Sales`",
            &["amount".into(), "`key```".into()],
        )
        .unwrap();
        assert!(source.queries[0].contains("ORDER BY ORDINAL_POSITION"));
        let mut target = Fixture::default();
        let result = create_target_table(&mut target, "postgresql", "", schema).unwrap();
        assert_eq!(
            target.statements,
            [r#"CREATE TABLE "Sales" ("Amount" NUMERIC(12,2), "key`" NUMERIC(20,0) NOT NULL)"#]
        );
        assert_eq!(
            result,
            json!({"table": "\"Sales\"", "columns": ["\"Amount\"", "\"key`\""], "sourceTable": "`source`.`Sales`", "sourceColumns": ["`Amount`", "`key```"]})
        );
    }

    #[test]
    fn preserves_native_type_parameters_and_validates_before_writing() {
        assert_eq!(
            target_type("postgresql", "postgresql", "timestamp(3) with time zone").unwrap(),
            "timestamp(3) with time zone"
        );
        assert_eq!(
            target_type("oracle", "oracle", "VARCHAR2(80 CHAR)").unwrap(),
            "varchar2(80 char)"
        );
        assert_eq!(
            target_type("oracle", "oracle", "BINARY_DOUBLE").unwrap(),
            "binary_double"
        );
        assert_eq!(
            target_type("oracle", "postgresql", "NUMBER(12,2)").unwrap(),
            "NUMERIC(12,2)"
        );
        assert!(target_identifier("postgresql", &"界".repeat(22)).is_err());
        assert!(target_type("mysql", "postgresql", "json").is_err());
        let schema = CreateTableSchema {
            kind: "postgresql".to_owned(),
            owner: "public".to_owned(),
            table: "source".to_owned(),
            columns: vec![CreateColumn {
                name: "unsupported".to_owned(),
                data_type: "integer[]".to_owned(),
                nullable: false,
            }],
        };
        let mut target = Fixture::default();
        assert!(create_target_table(&mut target, "postgresql", "copy", schema).is_err());
        assert!(target.statements.is_empty());
    }
}
