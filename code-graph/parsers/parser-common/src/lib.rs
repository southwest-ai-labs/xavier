use codegraph_types::{FileToParse, Language, PluginRequest, PluginResponse, Symbol};
use std::io::{self, Read, Write};
use tree_sitter::Node;

pub fn compact_node_signature(node: Node, source: &str) -> Option<String> {
    let raw = node.utf8_text(source.as_bytes()).ok()?;
    let header = if let Some(body) = node.child_by_field_name("body") {
        let index = body.start_byte().saturating_sub(node.start_byte());
        format!("{} {{ ... }}", raw.get(..index).unwrap_or(raw))
    } else {
        match raw.find('{') {
            Some(index) => format!("{} {{ ... }}", &raw[..index]),
            None => raw
                .find(';')
                .map(|index| raw[..=index].to_string())
                .unwrap_or_else(|| raw.lines().next().unwrap_or(raw).to_string()),
        }
    };

    let compact = header.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        None
    } else if compact.len() > 400 {
        Some(format!(
            "{}...",
            compact.chars().take(400).collect::<String>()
        ))
    } else {
        Some(compact)
    }
}

pub fn cyclomatic_complexity(node: Node, source: &str) -> f32 {
    fn count(node: Node, _source: &str) -> usize {
        let kind = node.kind();
        let mut total = if matches!(
            kind,
            "if_expression"
                | "if_statement"
                | "elif_clause"
                | "else_if_clause"
                | "while_expression"
                | "while_statement"
                | "for_expression"
                | "for_statement"
                | "for_in_clause"
                | "enhanced_for_statement"
                | "loop_expression"
                | "match_expression"
                | "match_statement"
                | "switch_statement"
                | "case"
                | "conditional_expression"
                | "catch_clause"
                | "except_clause"
        ) {
            1
        } else {
            0
        };

        if kind == "binary_expression" || kind == "boolean_operator" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                let ck = child.kind();
                if ck == "&&" || ck == "||" || ck == "and" || ck == "or" {
                    total += 1;
                }
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            total += count(child, _source);
        }
        total
    }

    1.0 + count(node, source) as f32
}

pub fn run_plugin_io<R, W, F>(mut reader: R, mut writer: W, mut parse_file: F) -> anyhow::Result<()>
where
    R: Read,
    W: Write,
    F: FnMut(&Language, &FileToParse) -> anyhow::Result<Vec<Symbol>>,
{
    let mut buffer = String::new();
    reader.read_to_string(&mut buffer)?;

    if buffer.trim().is_empty() {
        return Ok(());
    }

    let request: PluginRequest = match serde_json::from_str(&buffer) {
        Ok(req) => req,
        Err(e) => {
            let response = PluginResponse {
                symbols: vec![],
                error: Some(format!("Failed to parse request: {}", e)),
            };
            writeln!(writer, "{}", serde_json::to_string(&response)?)?;
            return Ok(());
        }
    };

    let mut all_symbols = Vec::new();
    for file in &request.files {
        match parse_file(&request.language, file) {
            Ok(syms) => {
                all_symbols.extend(syms);
            }
            Err(e) => {
                let response = PluginResponse {
                    symbols: vec![],
                    error: Some(format!("Failed to parse: {}", e)),
                };
                writeln!(writer, "{}", serde_json::to_string(&response)?)?;
                return Ok(());
            }
        }
    }

    let response = PluginResponse {
        symbols: all_symbols,
        error: None,
    };
    writeln!(writer, "{}", serde_json::to_string(&response)?)?;
    Ok(())
}

pub fn run_plugin_stdio<F>(parse_file: F) -> anyhow::Result<()>
where
    F: FnMut(&Language, &FileToParse) -> anyhow::Result<Vec<Symbol>>,
{
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_plugin_io(stdin.lock(), stdout.lock(), parse_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_types::SymbolKind;
    use tree_sitter::Parser;

    fn parse_rust(source: &str) -> tree_sitter::Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("rust grammar");
        parser.parse(source.as_bytes(), None).expect("parse rust")
    }

    fn parse_python(source: &str) -> tree_sitter::Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("python grammar");
        parser.parse(source.as_bytes(), None).expect("parse python")
    }

    fn sample_symbol(name: &str, file_path: &str) -> Symbol {
        Symbol {
            id: None,
            stable_id: None,
            name: name.to_string(),
            kind: SymbolKind::Function,
            lang: Language::Rust,
            file_path: file_path.to_string(),
            start_line: 1,
            end_line: 1,
            start_col: 0,
            end_col: 10,
            signature: Some(format!("fn {}() {{ ... }}", name)),
            parent: None,
            complexity: Some(1.0),
        }
    }

    #[test]
    fn compact_signature_replaces_body_field_and_normalizes_whitespace() {
        let source = "pub fn   compute(\n    a: i32,\n    b: i32,\n) -> i32 {\n    a + b\n}";
        let tree = parse_rust(source);
        let func = tree.root_node().child(0).expect("function_item");

        assert_eq!(
            compact_node_signature(func, source),
            Some("pub fn compute( a: i32, b: i32, ) -> i32 { ... }".to_string())
        );
    }

    #[test]
    fn compact_signature_handles_semicolon_statement_and_truncates_over_400_chars() {
        let const_src = "const ANSWER: usize = 42;\n";
        let tree = parse_rust(const_src);
        let item = tree.root_node().child(0).expect("const_item");
        assert_eq!(
            compact_node_signature(item, const_src),
            Some("const ANSWER: usize = 42;".to_string())
        );

        let long_params = (0..60)
            .map(|i| format!("param_{i}: usize"))
            .collect::<Vec<_>>()
            .join(", ");
        let long_src = format!("pub fn very_long({long_params}) {{ }}");
        let long_tree = parse_rust(&long_src);
        let long_fn = long_tree.root_node().child(0).expect("function_item");
        let sig = compact_node_signature(long_fn, &long_src).expect("signature");
        assert!(sig.ends_with("..."));
        assert_eq!(sig.chars().count(), 403);
    }

    #[test]
    fn cyclomatic_complexity_counts_rust_branches_and_boolean_ops() {
        let simple = "fn simple() { let x = 1; }";
        let simple_tree = parse_rust(simple);
        let simple_fn = simple_tree.root_node().child(0).expect("fn");
        assert_eq!(cyclomatic_complexity(simple_fn, simple), 1.0);

        let complex = r#"
fn complex(a: bool, b: bool, n: i32) {
    if a && b || !a {
        for _ in 0..n {
            while n > 0 {
                match n {
                    0 => break,
                    _ => {}
                }
            }
        }
    }
}
"#;
        let complex_tree = parse_rust(complex);
        let complex_fn = complex_tree.root_node().child(0).expect("fn");
        // base 1 + if (1) + && (1) + || (1) + for (1) + while (1) + match (1) = 7
        assert_eq!(cyclomatic_complexity(complex_fn, complex), 7.0);
    }

    #[test]
    fn cyclomatic_complexity_counts_python_clauses_and_boolean_ops() {
        let source = r#"
def check(a, b):
    try:
        if a and b:
            return 1
        elif a or b:
            return 2
    except Exception:
        return 0
"#;
        let tree = parse_python(source);
        let func = tree.root_node().child(0).expect("function_definition");
        // base 1 + if (1) + and (1) + elif (1) + or (1) + except (1) = 6
        assert_eq!(cyclomatic_complexity(func, source), 6.0);
    }

    #[test]
    fn run_plugin_io_skips_empty_and_whitespace_only_stdin() {
        for input in ["", "   \n\t  "] {
            let mut out = Vec::new();
            let mut called = false;
            run_plugin_io(input.as_bytes(), &mut out, |_lang, _file| {
                called = true;
                Ok(vec![])
            })
            .expect("empty stdin succeeds");
            assert!(!called);
            assert!(out.is_empty());
        }
    }

    #[test]
    fn run_plugin_io_reports_malformed_json_error() {
        let mut out = Vec::new();
        run_plugin_io("{bad json".as_bytes(), &mut out, |_lang, _file| Ok(vec![]))
            .expect("malformed json writes PluginResponse");

        let resp: PluginResponse = serde_json::from_slice(&out).expect("valid json response");
        assert!(resp.symbols.is_empty());
        let err = resp.error.expect("error message");
        assert!(
            err.starts_with("Failed to parse request: "),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn run_plugin_io_reports_parser_error() {
        let req = PluginRequest {
            language: Language::Rust,
            files: vec![FileToParse {
                path: "broken.rs".to_string(),
                source: "fn broken(".to_string(),
            }],
        };
        let input = serde_json::to_vec(&req).expect("serialize request");
        let mut out = Vec::new();

        run_plugin_io(input.as_slice(), &mut out, |_lang, _file| {
            Err(anyhow::anyhow!("boom"))
        })
        .expect("parser error writes PluginResponse");

        let resp: PluginResponse = serde_json::from_slice(&out).expect("valid json response");
        assert!(resp.symbols.is_empty());
        assert_eq!(resp.error.as_deref(), Some("Failed to parse: boom"));
    }

    #[test]
    fn run_plugin_io_aggregates_valid_multi_file_responses() {
        let req = PluginRequest {
            language: Language::TypeScript,
            files: vec![
                FileToParse {
                    path: "a.ts".to_string(),
                    source: "export function a() {}".to_string(),
                },
                FileToParse {
                    path: "b.tsx".to_string(),
                    source: "export function b() {}".to_string(),
                },
            ],
        };
        let input = serde_json::to_vec(&req).expect("serialize request");
        let mut out = Vec::new();
        let mut seen = Vec::new();

        run_plugin_io(input.as_slice(), &mut out, |lang, file| {
            seen.push((lang.clone(), file.path.clone()));
            Ok(vec![sample_symbol(&file.path, &file.path)])
        })
        .expect("multi-file response succeeds");

        assert_eq!(
            seen,
            vec![
                (Language::TypeScript, "a.ts".to_string()),
                (Language::TypeScript, "b.tsx".to_string()),
            ]
        );
        let resp: PluginResponse = serde_json::from_slice(&out).expect("valid json response");
        assert!(resp.error.is_none());
        assert_eq!(resp.symbols.len(), 2);
        assert_eq!(resp.symbols[0].name, "a.ts");
        assert_eq!(resp.symbols[1].name, "b.tsx");
    }
}
