use crate::db::Conn;
use crate::record::Column;
use anyhow::{Context, Result, bail, ensure};

pub(crate) fn discover(
    conn: &mut dyn Conn,
    kind: &str,
    table: Option<&str>,
) -> Result<Vec<String>> {
    let quote = if kind == "mysql" { '`' } else { '"' };
    let sql = match table {
        None => match kind {
            "mysql" => "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME",
            "postgresql" => "SELECT table_schema, table_name FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema') AND table_schema NOT LIKE 'pg_temp_%' ORDER BY table_schema, table_name",
            "oracle" => "SELECT OWNER, TABLE_NAME FROM ALL_TABLES WHERE OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') UNION SELECT OWNER, VIEW_NAME FROM ALL_VIEWS WHERE OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') ORDER BY 1, 2",
            _ => bail!("不支持的数据源类型"),
        }
        .to_owned(),
        Some(table) => {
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
            match kind {
                "mysql" => format!("SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE BINARY TABLE_SCHEMA = BINARY {schema} AND BINARY TABLE_NAME = BINARY {table} ORDER BY ORDINAL_POSITION"),
                "postgresql" => format!("SELECT column_name FROM information_schema.columns WHERE table_schema = {schema} AND table_name = {table} ORDER BY ordinal_position"),
                "oracle" => format!("SELECT COLUMN_NAME FROM ALL_TAB_COLUMNS WHERE OWNER = {schema} AND TABLE_NAME = {table} ORDER BY COLUMN_ID"),
                _ => unreachable!(),
            }
        }
    };
    let mut names = Vec::new();
    conn.read_rows(&sql, &mut |record| {
        ensure!(names.len() < 5000, "表或字段数量超过 5000，请手动填写");
        let name = match record.columns.as_slice() {
            [Column::String(schema), Column::String(table)]
                if table.len() + schema.len() <= 1024 =>
            {
                format!("{}.{}", quoted(quote, schema), quoted(quote, table))
            }
            [Column::String(column)] if column.len() <= 1024 => quoted(quote, column),
            _ => bail!("数据库返回的元数据格式无效"),
        };
        names.push(name);
        Ok(())
    })?;
    Ok(names)
}

fn quoted(quote: char, name: &str) -> String {
    let inner = name.replace(quote, &format!("{quote}{quote}"));
    format!("{quote}{inner}{quote}")
}

fn literal(kind: &str, name: &str) -> String {
    match kind {
        "mysql" => {
            let hex: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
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
}
