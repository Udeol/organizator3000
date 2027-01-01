//! Classifies migration statements, so forbidden ones are rejected before they run.
//!
//! Statements are split by SQLite itself (`rusqlite::Batch`); this module only looks at
//! the leading tokens of one statement's text.

/// What a migration statement is allowed to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Ends or nests transactions, or touches other databases: never allowed.
    TransactionControl,
    /// Adds schema or data without changing what exists: allowed in minor versions.
    Additive,
    /// Anything else (DROP, RENAME, UPDATE, DELETE...): major versions only.
    Breaking,
}

pub(crate) fn classify(sql: &str) -> Kind {
    let tokens = leading_tokens(sql, 5);
    let word = |i: usize| tokens.get(i).map(String::as_str).unwrap_or("");
    match word(0) {
        "BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "VACUUM" | "ATTACH"
        | "DETACH" => Kind::TransactionControl,
        // INSERT OR REPLACE overwrites existing rows.
        "INSERT" if word(1) == "OR" && word(2) == "REPLACE" => Kind::Breaking,
        "INSERT" => Kind::Additive,
        "CREATE" => match (word(1), word(2)) {
            ("TABLE", _) | ("INDEX", _) | ("UNIQUE", "INDEX") => Kind::Additive,
            _ => Kind::Breaking,
        },
        // ALTER TABLE <name> ADD [COLUMN] ...
        "ALTER" if word(1) == "TABLE" && word(3) == "ADD" => Kind::Additive,
        _ => Kind::Breaking,
    }
}

/// First `n` tokens, skipping whitespace and comments. Keywords are uppercased; quoted
/// identifiers count as one token whatever they contain.
fn leading_tokens(sql: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = sql.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() && tokens.len() < n {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if let Some(close) = closing_quote(c) {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i] != close {
                i += 1;
            }
            i += 1;
            tokens.push(chars[start..i.min(chars.len())].iter().collect());
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect::<String>().to_uppercase());
        } else {
            tokens.push(c.to_string());
            i += 1;
        }
    }
    tokens
}

fn closing_quote(c: char) -> Option<char> {
    match c {
        '"' => Some('"'),
        '`' => Some('`'),
        '\'' => Some('\''),
        '[' => Some(']'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_control_is_detected() {
        for sql in [
            "COMMIT",
            "commit transaction",
            "BEGIN IMMEDIATE",
            "END",
            "ROLLBACK TO sp",
            "SAVEPOINT sp",
            "RELEASE sp",
            "VACUUM",
            "ATTACH 'x.db' AS x",
            "DETACH x",
            "  -- comment\n  /* block */ COMMIT",
        ] {
            assert_eq!(classify(sql), Kind::TransactionControl, "{sql}");
        }
    }

    #[test]
    fn additive_statements() {
        for sql in [
            "CREATE TABLE note (id TEXT)",
            "create table if not exists note (id TEXT)",
            "CREATE INDEX idx ON note (id)",
            "CREATE UNIQUE INDEX idx ON note (id)",
            "INSERT INTO note VALUES ('a')",
            "ALTER TABLE note ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE note ADD pinned INTEGER",
            "ALTER TABLE \"my note\" ADD COLUMN x INTEGER",
            "ALTER TABLE [my note] ADD COLUMN x INTEGER",
        ] {
            assert_eq!(classify(sql), Kind::Additive, "{sql}");
        }
    }

    #[test]
    fn breaking_statements() {
        for sql in [
            "DROP TABLE note",
            "DROP INDEX idx",
            "ALTER TABLE note RENAME TO memo",
            "ALTER TABLE note RENAME COLUMN body TO text",
            "ALTER TABLE note DROP COLUMN body",
            "ALTER TABLE \"add\" RENAME TO x",
            "UPDATE note SET body = ''",
            "DELETE FROM note",
            "CREATE TRIGGER t AFTER INSERT ON note BEGIN SELECT 1; END",
            "CREATE VIEW v AS SELECT 1",
            "CREATE TEMP TABLE t (x)",
            "PRAGMA foreign_keys = ON",
            "REPLACE INTO note VALUES ('a')",
            "INSERT OR REPLACE INTO note VALUES ('a')",
        ] {
            assert_eq!(classify(sql), Kind::Breaking, "{sql}");
        }
    }

    #[test]
    fn keyword_inside_identifier_is_not_a_keyword() {
        assert_eq!(classify("CREATE TABLE end_date (x)"), Kind::Additive);
        assert_eq!(
            classify("INSERT INTO \"commit\" VALUES (1)"),
            Kind::Additive
        );
    }
}
