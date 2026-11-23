// Column types matching DataX's type system
use std::fmt;

#[derive(Debug, Clone)]
pub enum Column {
    Null,
    Long(i64),
    Double(f64),
    Decimal(String), // For precision preservation
    String(String),
    Date(String),    // ISO format
    Time(String),
    DateTime(String),
    Bool(bool),
    Bytes(Vec<u8>),
}

impl Column {
    pub fn byte_size(&self) -> usize {
        match self {
            Column::Null => 0,
            Column::Long(_) | Column::Double(_) => 8,
            Column::Bool(_) => 1,
            Column::Decimal(s) | Column::String(s) | Column::Date(s) | Column::Time(s) | Column::DateTime(s) => s.len(),
            Column::Bytes(b) => b.len(),
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            Column::Null => String::new(),
            Column::Long(n) => n.to_string(),
            Column::Double(n) => n.to_string(),
            Column::Decimal(s) => s.clone(),
            Column::String(s) | Column::Date(s) | Column::Time(s) | Column::DateTime(s) => s.clone(),
            Column::Bool(b) => b.to_string(),
            Column::Bytes(b) => String::from_utf8_lossy(b).to_string(),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Column::Null)
    }
}

impl fmt::Display for Column {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Column::Null => write!(f, "NULL"),
            Column::Long(n) => write!(f, "{}", n),
            Column::Double(n) => write!(f, "{}", n),
            Column::Decimal(s) => write!(f, "{}", s),
            Column::String(s) => write!(f, "{}", s),
            Column::Date(s) | Column::Time(s) | Column::DateTime(s) => write!(f, "{}", s),
            Column::Bool(b) => write!(f, "{}", b),
            Column::Bytes(b) => write!(f, "<{} bytes>", b.len()),
        }
    }
}

pub struct Record {
    pub columns: Vec<Column>,
}

impl Record {
    pub fn new(columns: Vec<Column>) -> Self {
        Record { columns }
    }

    pub fn byte_size(&self) -> usize {
        self.columns.iter().map(|c| c.byte_size()).sum()
    }
}
