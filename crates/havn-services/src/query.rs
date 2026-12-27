//! What a query in the console came back with, read from what the
//! database's own client printed.

/// The answer to one query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Every row the query returned, in order.
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Changed {
        rows: u64,
    },
    /// The database refused to write because the session only reads.
    /// `verb` is the statement's first word, upper case.
    ReadOnly {
        verb: String,
    },
    Error(String),
}

/// Reads comma-separated values as PostgreSQL's `psql --csv` writes them:
/// fields with commas, quotes or line breaks are quoted, quotes doubled.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => record.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

/// Reads lines of tab-separated values as `mysql --batch` writes them: tabs,
/// line breaks and backslashes inside a value are escaped with a backslash.
pub(crate) fn parse_tsv(lines: &[&str]) -> Vec<Vec<String>> {
    let records = lines.iter();
    records
        .map(|line| line.split('\t').map(unescape_tsv).collect())
        .collect()
}

fn unescape_tsv(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// A database's error line as a sentence: capital first, full stop last.
pub(crate) fn sentence(line: &str) -> String {
    let line = line.trim().trim_end_matches('.');
    let mut chars = line.chars();
    let Some(first) = chars.next() else {
        return "The database refused the query without saying why.".to_owned();
    };
    format!("{}{}.", first.to_uppercase(), chars.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_keeps_commas_quotes_and_line_breaks_inside_quotes() {
        let text = "id,note\n1,\"a, b\"\n2,\"say \"\"hi\"\"\nthere\"\n";
        assert_eq!(
            parse_csv(text),
            vec![
                vec!["id".to_owned(), "note".to_owned()],
                vec!["1".to_owned(), "a, b".to_owned()],
                vec!["2".to_owned(), "say \"hi\"\nthere".to_owned()],
            ]
        );
    }

    #[test]
    fn tsv_unescapes_what_mysql_escapes() {
        assert_eq!(
            parse_tsv(&["a\tb", "x\\ty\tline\\nbreak"]),
            vec![
                vec!["a".to_owned(), "b".to_owned()],
                vec!["x\ty".to_owned(), "line\nbreak".to_owned()],
            ]
        );
    }

    #[test]
    fn an_error_line_becomes_a_sentence() {
        assert_eq!(
            sentence("relation \"nope\" does not exist"),
            "Relation \"nope\" does not exist."
        );
    }
}
