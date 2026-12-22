//! Dialect helpers (DATA-00-3, DATA-00-4).
//!
//! Store code is written **once** with `?` placeholders and no backend branch;
//! every difference between SQLite and PostgreSQL is hidden behind these
//! helpers. [`prepare`] is the single entry point that rewrites a statement for
//! the active backend; the rest build small SQL fragments.

use crate::backend::Backend;

/// Rewrite a `?`-placeholder statement for `backend`.
///
/// SQLite consumes `?` directly; PostgreSQL needs `$1, $2, …`, so every `?`
/// **outside** string literals, quoted identifiers and comments becomes the
/// next positional marker. Runs of literal `%` are left untouched (SQLite and
/// `sqlx`/PostgreSQL treat `%` as an ordinary character).
pub fn prepare(backend: Backend, sql: &str) -> String {
    match backend {
        Backend::Sqlite => sql.to_string(),
        Backend::Postgres => translate_placeholders(sql),
    }
}

/// Translate `?` placeholders to `$n` outside literals, identifiers and
/// comments. Exposed for testing and for callers that build SQL by hand.
pub fn translate_placeholders(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(sql.len() + 8);
    let mut i = 0;
    let mut index = 0u32;
    while i < n {
        let c = chars[i];
        match c {
            // Single-quoted string literal (with '' escaping).
            '\'' => {
                out.push(c);
                i += 1;
                while i < n {
                    out.push(chars[i]);
                    if chars[i] == '\'' {
                        if i + 1 < n && chars[i + 1] == '\'' {
                            out.push('\'');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            // Double-quoted identifier.
            '"' => {
                out.push(c);
                i += 1;
                while i < n {
                    out.push(chars[i]);
                    if chars[i] == '"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            // Line comment.
            '-' if i + 1 < n && chars[i + 1] == '-' => {
                while i < n && chars[i] != '\n' {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            // Block comment.
            '/' if i + 1 < n && chars[i + 1] == '*' => {
                out.push('/');
                out.push('*');
                i += 2;
                while i < n {
                    out.push(chars[i]);
                    if chars[i] == '*' && i + 1 < n && chars[i + 1] == '/' {
                        out.push('/');
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            '?' => {
                index += 1;
                out.push('$');
                out.push_str(&index.to_string());
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    out
}

/// The column that orders rows by insertion: SQLite's implicit `rowid`, or the
/// server backend's `id` (DATA-00-4).
pub fn insertion_order_col(backend: Backend) -> &'static str {
    match backend {
        Backend::Sqlite => "rowid",
        Backend::Postgres => "id",
    }
}

/// A case-insensitive equality predicate for `column` (DATA-00-4). The caller
/// binds the comparison value as the next `?` placeholder.
pub fn ci_eq(column: &str) -> String {
    format!("lower({column}) = lower(?)")
}

/// A fractional-days expression between two ISO-8601 text timestamps
/// (DATA-00-4). Used by retention/age queries.
pub fn days_between_sql(backend: Backend, start: &str, end: &str) -> String {
    match backend {
        Backend::Sqlite => format!("(julianday({end}) - julianday({start}))"),
        Backend::Postgres => {
            format!("(EXTRACT(EPOCH FROM ({end}::timestamptz - {start}::timestamptz)) / 86400.0)")
        }
    }
}

/// SQL that answers "does this table exist?" — one row with a boolean column
/// when it does (DATA-00-4).
pub fn table_exists_sql(backend: Backend, table: &str) -> String {
    match backend {
        Backend::Sqlite => {
            format!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{table}'")
        }
        Backend::Postgres => format!(
            "SELECT 1 FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = '{table}'"
        ),
    }
}

/// SQL that lists a table's declared column names in order (DATA-00-4).
pub fn column_names_sql(backend: Backend, table: &str) -> String {
    match backend {
        // PRAGMA cannot be parameterised; the table name is a caller-supplied
        // identifier, never user input.
        Backend::Sqlite => format!("SELECT name FROM pragma_table_info('{table}')"),
        Backend::Postgres => format!(
            "SELECT column_name FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '{table}' ORDER BY ordinal_position"
        ),
    }
}

/// `sql` with `RETURNING id` appended for backends that need it to report a new
/// row's identity. SQLite uses `last_insert_rowid()` instead, so the statement
/// is returned unchanged (DATA-00-4).
pub fn insert_returning_id_sql(backend: Backend, insert: &str) -> String {
    match backend {
        Backend::Sqlite => insert.to_string(),
        Backend::Postgres => format!("{insert} RETURNING id"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_sqlite_placeholders() {
        assert_eq!(prepare(Backend::Sqlite, "SELECT ?"), "SELECT ?");
    }

    #[test]
    fn renumbers_for_postgres() {
        assert_eq!(
            prepare(Backend::Postgres, "INSERT INTO t (a, b) VALUES (?, ?)"),
            "INSERT INTO t (a, b) VALUES ($1, $2)"
        );
    }

    #[test]
    fn ignores_placeholders_inside_literals_and_comments() {
        let sql = "SELECT '?' AS q, \"a?\" -- ? comment\n, ? /* ? */";
        let out = translate_placeholders(sql);
        assert!(out.contains("'?' AS q"));
        assert!(out.contains("\"a?\""));
        assert!(out.contains("-- ? comment"));
        assert!(out.contains("/* ? */"));
        assert!(out.contains(", $1 "));
    }

    #[test]
    fn insertion_order_differs_by_backend() {
        assert_eq!(insertion_order_col(Backend::Sqlite), "rowid");
        assert_eq!(insertion_order_col(Backend::Postgres), "id");
    }

    #[test]
    fn append_returning_id_only_for_postgres() {
        assert_eq!(
            insert_returning_id_sql(Backend::Postgres, "INSERT INTO t(a) VALUES (?)"),
            "INSERT INTO t(a) VALUES (?) RETURNING id"
        );
        assert_eq!(
            insert_returning_id_sql(Backend::Sqlite, "INSERT INTO t(a) VALUES (?)"),
            "INSERT INTO t(a) VALUES (?)"
        );
    }
}
