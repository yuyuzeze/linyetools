//! A tiny Markdown template language for `template.md` (meeting minutes). Rendered against a
//! `serde_json::Value`.
//!
//! - `{{name}}`, `{{topic.title}}`: a value by dotted path. Strings print as-is, numbers and
//!   booleans as text, lists of plain values joined with `, `, null and objects as nothing.
//! - `{{#each topics as topic}} … {{/each}}`: repeat for each list item; inside, `topic.x` reads
//!   the item and `{{@number}}` is its 1-based position.
//! - `{{#if name}} … {{else}} … {{/if}}`: the first part when the value is truthy (not null,
//!   false, `""`, `[]` or `{}`); `{{else}}` is optional.
//! - `{{! comment }}` prints nothing.
//!
//! A block tag (`#each`, `#if`, `else`, `/each`, `/if`, comment) that is alone on its line takes the
//! whole line with it, so templates can put tags on their own lines without leaving blank lines.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    Var(String),
    Each { path: String, alias: String, body: Vec<Node> },
    If { path: String, then: Vec<Node>, otherwise: Vec<Node> },
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Text(String),
    Tag(String),
}

fn is_block(tag: &str) -> bool {
    tag.starts_with('#') || tag.starts_with('/') || tag.starts_with('!') || tag == "else"
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut rest = src;
    while let Some(open) = rest.find("{{") {
        if open > 0 {
            toks.push(Tok::Text(rest[..open].to_string()));
        }
        let after = &rest[open + 2..];
        let close = after.find("}}").ok_or_else(|| "unclosed {{".to_string())?;
        toks.push(Tok::Tag(after[..close].trim().to_string()));
        rest = &after[close + 2..];
    }
    if !rest.is_empty() {
        toks.push(Tok::Text(rest.to_string()));
    }
    // Standalone block tags take their whole line. `stripped[j]`: tag j already took its line, so
    // an emptied text right after it still starts a line.
    let mut stripped = vec![false; toks.len()];
    for i in 0..toks.len() {
        let Tok::Tag(tag) = &toks[i] else { continue };
        if !is_block(tag) {
            continue;
        }
        let before_ok = match i.checked_sub(1).map(|j| &toks[j]) {
            None => true,
            Some(Tok::Text(t)) => {
                let tail = t.rsplit('\n').next().unwrap_or("");
                let line_start = t.contains('\n') || i == 1 || (i >= 2 && stripped[i - 2]);
                tail.chars().all(|c| c == ' ' || c == '\t') && line_start
            }
            Some(Tok::Tag(_)) => false,
        };
        let after_ok = match toks.get(i + 1) {
            None => true,
            Some(Tok::Text(t)) => {
                let head = t.split('\n').next().unwrap_or("");
                head.trim_end_matches('\r').chars().all(|c| c == ' ' || c == '\t') && (t.contains('\n') || i + 2 == toks.len())
            }
            Some(Tok::Tag(_)) => false,
        };
        if !(before_ok && after_ok) {
            continue;
        }
        stripped[i] = true;
        if i > 0
            && let Tok::Text(t) = &mut toks[i - 1]
        {
            let keep = t.rfind('\n').map(|p| p + 1).unwrap_or(0);
            t.truncate(keep);
        }
        if let Some(Tok::Text(t)) = toks.get_mut(i + 1) {
            *t = match t.find('\n') {
                Some(p) => t[p + 1..].to_string(),
                None => String::new(),
            };
        }
    }
    Ok(toks)
}

fn parse(src: &str) -> Result<Vec<Node>, String> {
    enum Frame {
        Each(String, String, Vec<Node>),
        If(String, Vec<Node>, Option<Vec<Node>>),
    }
    let mut stack: Vec<Frame> = Vec::new();
    let mut top: Vec<Node> = Vec::new();
    fn current<'a>(stack: &'a mut [Frame], top: &'a mut Vec<Node>) -> &'a mut Vec<Node> {
        match stack.last_mut() {
            None => top,
            Some(Frame::Each(_, _, body)) => body,
            Some(Frame::If(_, then, None)) => then,
            Some(Frame::If(_, _, Some(otherwise))) => otherwise,
        }
    }
    for tok in tokenize(src)? {
        match tok {
            Tok::Text(t) if t.is_empty() => {}
            Tok::Text(t) => current(&mut stack, &mut top).push(Node::Text(t)),
            Tok::Tag(tag) if tag.starts_with('!') => {}
            Tok::Tag(tag) => {
                if let Some(rest) = tag.strip_prefix("#each ") {
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    match parts.as_slice() {
                        [path, "as", alias] => stack.push(Frame::Each(path.to_string(), alias.to_string(), Vec::new())),
                        _ => return Err(format!("bad each: {{{{{tag}}}}}")),
                    }
                } else if let Some(path) = tag.strip_prefix("#if ") {
                    stack.push(Frame::If(path.trim().to_string(), Vec::new(), None));
                } else if tag == "else" {
                    match stack.last_mut() {
                        Some(Frame::If(_, _, otherwise @ None)) => *otherwise = Some(Vec::new()),
                        _ => return Err("else outside if".into()),
                    }
                } else if tag == "/each" {
                    match stack.pop() {
                        Some(Frame::Each(path, alias, body)) => current(&mut stack, &mut top).push(Node::Each { path, alias, body }),
                        _ => return Err("unmatched /each".into()),
                    }
                } else if tag == "/if" {
                    match stack.pop() {
                        Some(Frame::If(path, then, otherwise)) => {
                            current(&mut stack, &mut top).push(Node::If { path, then, otherwise: otherwise.unwrap_or_default() })
                        }
                        _ => return Err("unmatched /if".into()),
                    }
                } else if tag.starts_with('#') || tag.starts_with('/') {
                    return Err(format!("unknown tag {{{{{tag}}}}}"));
                } else {
                    current(&mut stack, &mut top).push(Node::Var(tag));
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err("unclosed block".into());
    }
    Ok(top)
}

struct Scope<'a> {
    name: String,
    value: &'a Value,
    number: usize,
}

fn lookup<'a>(path: &str, root: &'a Value, scopes: &[Scope<'a>]) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut v = scopes
        .iter()
        .rev()
        .find(|s| s.name == first)
        .map(|s| s.value)
        .or_else(|| root.get(first))?;
    for p in parts {
        v = v.get(p)?;
    }
    Some(v)
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Number(_)) => true,
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(a) => a.iter().filter(|x| !x.is_object() && !x.is_array()).map(text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        Value::Null | Value::Object(_) => String::new(),
    }
}

fn render_nodes<'a>(nodes: &[Node], root: &'a Value, scopes: &mut Vec<Scope<'a>>, out: &mut String) {
    for node in nodes {
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Var(path) if path == "@number" => {
                if let Some(s) = scopes.last() {
                    out.push_str(&s.number.to_string());
                }
            }
            Node::Var(path) => {
                if let Some(v) = lookup(path, root, scopes) {
                    out.push_str(&text(v));
                }
            }
            Node::If { path, then, otherwise } => {
                let branch = if truthy(lookup(path, root, scopes)) { then } else { otherwise };
                render_nodes(branch, root, scopes, out);
            }
            Node::Each { path, alias, body } => {
                if let Some(Value::Array(items)) = lookup(path, root, scopes) {
                    for (i, item) in items.iter().enumerate() {
                        scopes.push(Scope { name: alias.clone(), value: item, number: i + 1 });
                        render_nodes(body, root, scopes, out);
                        scopes.pop();
                    }
                }
            }
        }
    }
}

/// Renders `template` against `data`. Errors name the first syntax problem.
pub fn render(template: &str, data: &Value) -> Result<String, String> {
    let nodes = parse(template)?;
    let mut out = String::new();
    render_nodes(&nodes, data, &mut Vec::new(), &mut out);
    Ok(out)
}

/// Checks a template's syntax without rendering it.
pub fn validate(template: &str) -> Result<(), String> {
    parse(template).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn variables_paths_and_lists() {
        let d = json!({"a": "x", "o": {"b": 2}, "l": ["p", "q"], "n": null});
        assert_eq!(render("{{a}}-{{o.b}}-{{l}}-{{n}}-{{missing}}", &d).unwrap(), "x-2-p, q--");
    }

    #[test]
    fn each_with_alias_number_and_nesting() {
        let d = json!({"topics": [{"t": "A", "p": ["1", "2"]}, {"t": "B", "p": []}], "title": "T"});
        let tpl = "# {{title}}\n{{#each topics as topic}}\n## {{@number}}. {{topic.t}}\n{{#each topic.p as point}}\n- {{point}} ({{title}})\n{{/each}}\n{{/each}}\nend\n";
        assert_eq!(render(tpl, &d).unwrap(), "# T\n## 1. A\n- 1 (T)\n- 2 (T)\n## 2. B\nend\n");
    }

    #[test]
    fn if_else_inline_and_standalone() {
        let d = json!({"yes": true, "empty": [], "s": ""});
        assert_eq!(render("a{{#if yes}}Y{{else}}N{{/if}}b", &d).unwrap(), "aYb");
        assert_eq!(render("{{#if empty}}\nfull\n{{else}}\nnone\n{{/if}}\n", &d).unwrap(), "none\n");
        assert_eq!(render("{{#if s}}x{{/if}}{{! hidden }}z", &d).unwrap(), "z");
    }

    #[test]
    fn syntax_errors_are_reported() {
        assert!(render("{{#each x}}{{/each}}", &json!({})).is_err());
        assert!(render("{{#if x}}", &json!({})).is_err());
        assert!(render("{{/if}}", &json!({})).is_err());
        assert!(render("{{oops", &json!({})).is_err());
        assert!(validate("{{#if a}}{{else}}{{/if}}").is_ok());
    }
}
