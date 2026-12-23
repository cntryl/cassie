use super::SourceColumns;

fn columns(sql: &str) -> Option<SourceColumns> {
    let parsed = crate::sql::parse_statement(sql).expect("parse");
    let plan = crate::planner::logical::build(&parsed);
    SourceColumns::of(&plan, &[])
}

fn reads(sql: &str, stored: &[&str]) -> Vec<bool> {
    let columns = columns(sql).expect("named columns");
    stored.iter().map(|name| columns.reads(name)).collect()
}
