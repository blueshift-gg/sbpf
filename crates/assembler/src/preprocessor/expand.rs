use {
    super::{
        SourceLine,
        macro_def::{MacroDef, scan_macro_definitions},
        source_map::SourceOrigin,
    },
    crate::errors::CompileError,
    std::{
        collections::HashMap,
        sync::atomic::{AtomicU64, Ordering},
    },
};

const MAX_EXPANSION_DEPTH: u32 = 100;

/// Global expansion counter for `\@` unique IDs
static EXPANSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// An expansion error paired with its source origin
#[derive(Debug)]
pub(crate) struct ExpandError {
    pub error: CompileError,
    pub origin: Option<SourceOrigin>,
}

/// Expand all macros, `.rept`, `.irp`, and `.if` directives in the given lines.
///
/// Returns the expanded lines and any errors encountered.
pub(crate) fn expand_macros(
    lines: Vec<SourceLine>,
) -> Result<(Vec<SourceLine>, Vec<ExpandError>), Vec<ExpandError>> {
    // Scan for macro definitions and separate them from regular lines
    let scan_result = scan_macro_definitions(lines);

    if !scan_result.errors.is_empty() {
        return Err(scan_result
            .errors
            .into_iter()
            .map(|(error, origin)| ExpandError {
                error,
                origin: Some(origin),
            })
            .collect());
    }

    let macros = scan_result.macros;
    let mut errors = Vec::new();
    let mut output = Vec::new();

    // Expand macro invocations in remaining lines
    for line in scan_result.remaining_lines {
        expand_line(&line, &macros, &mut output, &mut errors, 0);
    }

    // Now, handle .rept, .irp, and .if on the post-macro output
    let output = expand_repetitions(output)?;

    Ok((output, errors))
}

/// Expand a single line, checking if it's a macro invocation.
fn expand_line(
    line: &SourceLine,
    macros: &HashMap<String, MacroDef>,
    output: &mut Vec<SourceLine>,
    errors: &mut Vec<ExpandError>,
    depth: u32,
) {
    if depth > MAX_EXPANSION_DEPTH {
        errors.push(ExpandError {
            error: CompileError::MacroRecursionLimit {
                limit: MAX_EXPANSION_DEPTH,
                span: 0..0,
                custom_label: None,
            },
            origin: Some(line.origin.clone()),
        });
        return;
    }

    let trimmed = line.text.trim();

    // Check if the first token matches a known macro name
    let first_token = first_token(trimmed);
    if let Some(macro_def) = first_token.and_then(|name| macros.get(name)) {
        // A call can follow labels on the same line (`loop: INC r1`): keep the
        // labels as their own line and read the arguments after the name.
        let (labels, call) = split_labels(trimmed);
        if !labels.is_empty() {
            output.push(SourceLine {
                text: labels.to_string(),
                origin: line.origin.clone(),
            });
        }
        let args_str = call[macro_def.name.len()..].trim();
        let args = split_args(args_str);

        match bind_args(macro_def, &args) {
            Ok(bindings) => {
                let expansion_id = EXPANSION_COUNTER.fetch_add(1, Ordering::Relaxed);

                // Expand each body line with parameter substitution
                for body_line in &macro_def.body_lines {
                    let expanded_text = substitute(&body_line.text, &bindings, expansion_id);
                    let expanded_line = SourceLine {
                        text: expanded_text,
                        origin: SourceOrigin::with_macro_expansion(
                            body_line.origin.file_id,
                            body_line.origin.line,
                            macro_def.name.clone(),
                            line.origin.clone(),
                            depth + 1,
                        ),
                    };

                    // Rescan for further macro invocations
                    expand_line(&expanded_line, macros, output, errors, depth + 1);
                }
            }
            Err(e) => errors.push(ExpandError {
                error: e,
                origin: Some(line.origin.clone()),
            }),
        }
    } else {
        // Not a macro invocation, pass through
        output.push(line.clone());
    }
}

/// Extract the first whitespace-delimited token from a line.
/// Skips labels (tokens ending with ':').
fn first_token(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
        return None;
    }

    // If line starts with '.', it's a directive, not a macro
    if trimmed.starts_with('.') {
        return None;
    }

    let end = trimmed
        .find(|c: char| c.is_whitespace() || c == ',')
        .unwrap_or(trimmed.len());
    let token = &trimmed[..end];

    // Skip labels (they end with ':')
    if token.ends_with(':') {
        // Check if there's something after the label on the same line
        let rest = trimmed[end..].trim();
        if rest.is_empty() {
            return None;
        }
        return first_token(rest);
    }

    Some(token)
}

/// Split the labels in front of a macro call (`a: b: NAME args`) off the call.
fn split_labels(line: &str) -> (&str, &str) {
    let mut call = line;
    loop {
        let end = call
            .find(|c: char| c.is_whitespace() || c == ',')
            .unwrap_or(call.len());
        if !call[..end].ends_with(':') {
            break;
        }
        call = call[end..].trim_start();
    }
    (line[..line.len() - call.len()].trim_end(), call)
}

/// Split arguments by top-level commas, respecting quotes and brackets.
fn split_args(args_str: &str) -> Vec<String> {
    if args_str.is_empty() {
        return Vec::new();
    }

    let mut args = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32; // bracket depth
    let mut in_string = false;
    let mut escape_next = false;

    for ch in args_str.chars() {
        if escape_next {
            current.push(ch);
            escape_next = false;
            continue;
        }

        match ch {
            '\\' if in_string => {
                current.push(ch);
                escape_next = true;
            }
            '"' => {
                in_string = !in_string;
                current.push(ch);
            }
            '(' | '[' if !in_string => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' if !in_string => {
                depth -= 1;
                current.push(ch);
            }
            ',' if !in_string && depth == 0 => {
                args.push(current.trim().to_string());
                current = String::new();
            }
            _ => {
                current.push(ch);
            }
        }
    }

    let last = current.trim().to_string();
    if !last.is_empty() {
        args.push(last);
    }

    args
}

/// Bind arguments to macro parameters, producing a name->value map.
fn bind_args(
    macro_def: &MacroDef,
    args: &[String],
) -> Result<HashMap<String, String>, CompileError> {
    let mut bindings = HashMap::new();

    let required_count = macro_def
        .params
        .iter()
        .filter(|p| p.default.is_none() && !p.is_vararg)
        .count();

    let has_vararg = macro_def.params.iter().any(|p| p.is_vararg);

    // Check argument count
    if !has_vararg && args.len() > macro_def.params.len() {
        return Err(CompileError::MacroArgCount {
            name: macro_def.name.clone(),
            expected: macro_def.params.len(),
            got: args.len(),
            span: 0..0,
            custom_label: None,
        });
    }
    if args.len() < required_count {
        return Err(CompileError::MacroArgCount {
            name: macro_def.name.clone(),
            expected: required_count,
            got: args.len(),
            span: 0..0,
            custom_label: None,
        });
    }

    for (i, param) in macro_def.params.iter().enumerate() {
        if param.is_vararg {
            // Collect all remaining arguments
            let vararg_values: Vec<&str> = args.iter().skip(i).map(|s| s.as_str()).collect();
            bindings.insert(param.name.clone(), vararg_values.join(", "));
        } else if i < args.len() {
            bindings.insert(param.name.clone(), args[i].clone());
        } else if let Some(ref default) = param.default {
            bindings.insert(param.name.clone(), default.clone());
        }
        // required params without args already caught above
    }

    // Also add positional references (\1, \2, etc.)
    for (i, arg) in args.iter().enumerate() {
        bindings.insert((i + 1).to_string(), arg.clone());
    }

    Ok(bindings)
}

/// Perform parameter substitution on a single body line.
///
/// Handles:
/// - `\name` -> argument value
/// - `\@` -> unique expansion ID
/// - `\()` -> zero-width concatenation (disappears after adjacent substitution)
/// - `\\` -> literal `\`
fn substitute(line: &str, bindings: &HashMap<String, String>, expansion_id: u64) -> String {
    let mut result = String::with_capacity(line.len());
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '\\' && i + 1 < len {
            let next = chars[i + 1];

            if next == '\\' {
                // Escaped backslash
                result.push('\\');
                i += 2;
            } else if next == '@' {
                // Unique expansion ID
                result.push_str(&expansion_id.to_string());
                i += 2;
            } else if next == '(' && i + 2 < len && chars[i + 2] == ')' {
                // Token concatenation -- just skip it (zero-width separator)
                i += 3;
            } else if next.is_alphanumeric() || next == '_' {
                // Parameter reference: collect the name
                let start = i + 1;
                let mut end = start;
                while end < len && (chars[end].is_alphanumeric() || chars[end] == '_') {
                    end += 1;
                }
                let param_name: String = chars[start..end].iter().collect();

                if let Some(value) = bindings.get(&param_name) {
                    result.push_str(value);
                    // Check if followed by \() for concatenation
                    if end + 2 < len
                        && chars[end] == '\\'
                        && chars[end + 1] == '('
                        && chars[end + 2] == ')'
                    {
                        // Skip the \() separator
                        end += 3;
                    }
                } else {
                    // Unknown parameter -- keep as-is
                    result.push('\\');
                    result.push_str(&param_name);
                }
                i = end;
            } else {
                // Unknown escape, keep as-is
                result.push('\\');
                i += 1;
            }
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }

    result
}

/// If `trimmed` is the directive `name` followed by an argument, return the
/// trimmed argument (e.g. `directive_arg(".rept 3", ".rept") == Some("3")`).
fn directive_arg<'a>(trimmed: &'a str, name: &str) -> Option<&'a str> {
    trimmed
        .strip_prefix(name)
        .and_then(|r| r.starts_with(char::is_whitespace).then(|| r.trim()))
}

enum Guard {
    If { expr: String, in_else: bool },
    Irp(String),
    Rept(String),
}

/// Track the source blocks enclosing a definition during the forward scan.
#[derive(Default)]
pub(super) struct MacroScope {
    guards: Vec<Guard>,
}

impl MacroScope {
    pub(super) fn observe(&mut self, trimmed: &str) {
        // Only track directives outside macro bodies. Expansion still
        // handles the instruction stream and diagnoses malformed blocks.
        if let Some(expr) = directive_arg(trimmed, ".if") {
            self.guards.push(Guard::If {
                expr: expr.to_string(),
                in_else: false,
            });
        } else if let Some(args) = directive_arg(trimmed, ".irp") {
            self.guards.push(Guard::Irp(args.to_string()));
        } else if let Some(count) = directive_arg(trimmed, ".rept") {
            self.guards.push(Guard::Rept(count.to_string()));
        } else if trimmed == ".else"
            && let Some(Guard::If { in_else, .. }) = self.guards.last_mut()
        {
            *in_else = true;
        } else if matches!(trimmed, ".endif" | ".endr") {
            self.guards.pop();
        }
    }

    pub(super) fn is_active(&self) -> bool {
        guards_active(&self.guards, &HashMap::new())
    }
}

/// A definition is global if at least one iteration reaches it. Evaluate only
/// the enclosing directives, leaving the macro body for invocation time.
fn guards_active(guards: &[Guard], bindings: &HashMap<String, String>) -> bool {
    let Some((guard, rest)) = guards.split_first() else {
        return true;
    };
    let resolve = |text: &str| {
        if bindings.is_empty() {
            text.to_string()
        } else {
            substitute(text, bindings, 0)
        }
    };
    match guard {
        Guard::If { expr, in_else } => {
            eval_if_condition(&resolve(expr)) == Some(!in_else) && guards_active(rest, bindings)
        }
        Guard::Rept(count) => {
            eval_rept_count(&resolve(count)).is_some_and(|n| n > 0) && guards_active(rest, bindings)
        }
        Guard::Irp(args) => irp_args(&resolve(args)).is_some_and(|(name, values)| {
            // The outer iteration has already substituted its variable into
            // the entire body, including conditions in nested loops.
            if bindings.contains_key(name) {
                return !values.is_empty() && guards_active(rest, bindings);
            }
            let mut bindings = bindings.clone();
            values.into_iter().any(|value| {
                bindings.insert(name.to_string(), value);
                guards_active(rest, &bindings)
            })
        }),
    }
}

fn irp_args(rest: &str) -> Option<(&str, Vec<String>)> {
    let (name, values) = rest.split_once(',')?;
    Some((name.trim(), split_args(values.trim())))
}

/// Expand `.rept`, `.irp`, and `.if`/`.else`/`.endif` blocks
/// (these are processed after macro expansion).
fn expand_repetitions(lines: Vec<SourceLine>) -> Result<Vec<SourceLine>, Vec<ExpandError>> {
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].text.trim();

        if let Some(count_str) = directive_arg(trimmed, ".rept") {
            // Find matching .endr
            let (body, end_idx) = find_endr_block(&lines, i + 1, &lines[i].origin)?;

            match eval_rept_count(count_str) {
                Some(count) => {
                    // Recursively expand nested .rept/.irp inside the body
                    let expanded_body = expand_repetitions(body)?;
                    for _ in 0..count {
                        output.extend(expanded_body.iter().cloned());
                    }
                }
                None => {
                    errors.push(ExpandError {
                        error: CompileError::InvalidReptCount {
                            value: count_str.to_string(),
                            span: 0..0,
                            custom_label: None,
                        },
                        origin: Some(lines[i].origin.clone()),
                    });
                }
            }

            i = end_idx + 1;
        } else if let Some(rest) = directive_arg(trimmed, ".irp") {
            // Parse: .irp var, val1, val2, val3
            let (body, end_idx) = find_endr_block(&lines, i + 1, &lines[i].origin)?;

            if let Some((var_name, values)) = irp_args(rest) {
                for value in &values {
                    let mut bindings = HashMap::new();
                    bindings.insert(var_name.to_string(), value.clone());

                    // Substitute for this iteration first, then recursively
                    // expand any nested .rept/.irp in the result.
                    let mut iter_lines = Vec::with_capacity(body.len());
                    for body_line in &body {
                        let expansion_id = EXPANSION_COUNTER.fetch_add(1, Ordering::Relaxed);
                        let expanded_text = substitute(&body_line.text, &bindings, expansion_id);
                        iter_lines.push(SourceLine {
                            text: expanded_text,
                            origin: body_line.origin.clone(),
                        });
                    }
                    output.extend(expand_repetitions(iter_lines)?);
                }
            }

            i = end_idx + 1;
        } else if let Some(cond_str) = directive_arg(trimmed, ".if") {
            let (then_body, else_body, end_idx) = find_if_block(&lines, i + 1, &lines[i].origin)?;

            match eval_if_condition(cond_str) {
                Some(taken) => {
                    let body = if taken { then_body } else { else_body };
                    output.extend(expand_repetitions(body)?);
                }
                None => {
                    errors.push(ExpandError {
                        error: CompileError::InvalidIfCondition {
                            value: cond_str.to_string(),
                            span: 0..0,
                            custom_label: None,
                        },
                        origin: Some(lines[i].origin.clone()),
                    });
                }
            }

            i = end_idx + 1;
        } else if trimmed == ".else" || trimmed == ".endif" {
            let error = if trimmed == ".else" {
                CompileError::StrayElse {
                    span: 0..0,
                    custom_label: None,
                }
            } else {
                CompileError::StrayEndif {
                    span: 0..0,
                    custom_label: None,
                }
            };
            errors.push(ExpandError {
                error,
                origin: Some(lines[i].origin.clone()),
            });
            i += 1;
        } else {
            output.push(lines[i].clone());
            i += 1;
        }
    }

    if errors.is_empty() {
        Ok(output)
    } else {
        Err(errors)
    }
}

/// Evaluate a `.rept` count: a constant expression of number literals,
/// parentheses, unary minus, and `+ - * /`. Returns `None` on syntax errors,
/// overflow, division by zero, or a negative result.
fn eval_rept_count(s: &str) -> Option<usize> {
    usize::try_from(eval_const(s)?).ok()
}

/// Evaluate an expression, returning its value and the unconsumed remainder
/// (with leading whitespace already stripped). `*` and `/` bind tighter than
/// `+` and `-`, and operators of equal precedence fold left to right.
fn eval_const_expr(s: &str) -> Option<(i64, &str)> {
    let (mut acc, mut rest) = eval_const_product(s)?;
    loop {
        let r = rest.trim_start();
        let Some(op) = r.chars().next().filter(|c| matches!(c, '+' | '-')) else {
            return Some((acc, r));
        };
        let (rhs, r) = eval_const_product(&r[1..])?;
        acc = match op {
            '+' => acc.checked_add(rhs)?,
            _ => acc.checked_sub(rhs)?,
        };
        rest = r;
    }
}

/// Evaluate a run of terms joined by `*` and `/`.
fn eval_const_product(s: &str) -> Option<(i64, &str)> {
    let (mut acc, mut rest) = eval_const_term(s)?;
    loop {
        let r = rest.trim_start();
        let Some(op) = r.chars().next().filter(|c| matches!(c, '*' | '/')) else {
            return Some((acc, r));
        };
        let (rhs, r) = eval_const_term(&r[1..])?;
        acc = match op {
            '*' => acc.checked_mul(rhs)?,
            _ => acc.checked_div(rhs)?,
        };
        rest = r;
    }
}

/// Evaluate a parenthesised expression or a single number literal: decimal or
/// `0x`-prefixed hex, optionally negated, with `_` separators ignored.
fn eval_const_term(s: &str) -> Option<(i64, &str)> {
    let s = s.trim_start();
    if let Some(r) = s.strip_prefix('(') {
        let (value, r) = eval_const_expr(r)?;
        return Some((value, r.strip_prefix(')')?));
    }
    let (negative, s) = match s.strip_prefix('-') {
        Some(r) => (true, r.trim_start()),
        None => (false, s),
    };
    let (radix, s) = match s.strip_prefix("0x") {
        Some(r) => (16, r),
        None => (10, s),
    };
    let end = s
        .find(|c: char| !c.is_digit(radix) && c != '_')
        .unwrap_or(s.len());
    let value = i64::from_str_radix(&s[..end].replace('_', ""), radix).ok()?;
    Some((if negative { -value } else { value }, &s[end..]))
}

/// Evaluate a `.if` condition: an optional comparison (`== != <= >= < >`)
/// between two constant expressions, or a bare expression (non-zero = true).
fn eval_if_condition(s: &str) -> Option<bool> {
    for op in ["==", "!=", "<=", ">=", "<", ">"] {
        if let Some((lhs, rhs)) = s.split_once(op) {
            let (lhs, rhs) = (eval_const(lhs)?, eval_const(rhs)?);
            return Some(match op {
                "==" => lhs == rhs,
                "!=" => lhs != rhs,
                "<=" => lhs <= rhs,
                ">=" => lhs >= rhs,
                "<" => lhs < rhs,
                _ => lhs > rhs,
            });
        }
    }
    eval_const(s).map(|v| v != 0)
}

/// Evaluate an expression that must consume its entire input.
fn eval_const(s: &str) -> Option<i64> {
    let (value, rest) = eval_const_expr(s)?;
    rest.trim().is_empty().then_some(value)
}

/// Is this line a `.if <expr>` directive?
fn is_if_directive(trimmed: &str) -> bool {
    directive_arg(trimmed, ".if").is_some()
}

/// Find the matching `.else`/`.endif` for a `.if` block, handling nesting.
/// Returns (then_body, else_body, endif_idx).
#[allow(clippy::type_complexity)]
fn find_if_block(
    lines: &[SourceLine],
    start: usize,
    directive_origin: &SourceOrigin,
) -> Result<(Vec<SourceLine>, Vec<SourceLine>, usize), Vec<ExpandError>> {
    let mut depth = 1u32;
    let mut else_idx = None;

    for i in start..lines.len() {
        let trimmed = lines[i].text.trim();
        if is_if_directive(trimmed) {
            depth += 1;
        } else if trimmed == ".endif" {
            depth -= 1;
            if depth == 0 {
                let split = else_idx.unwrap_or(i);
                let then_body = lines[start..split].to_vec();
                let else_body = else_idx.map_or(Vec::new(), |e| lines[e + 1..i].to_vec());
                return Ok((then_body, else_body, i));
            }
        } else if trimmed == ".else" && depth == 1 {
            if else_idx.is_some() {
                return Err(vec![ExpandError {
                    error: CompileError::DuplicateElse {
                        span: 0..0,
                        custom_label: None,
                    },
                    origin: Some(lines[i].origin.clone()),
                }]);
            }
            else_idx = Some(i);
        }
    }

    Err(vec![ExpandError {
        error: CompileError::UnclosedIf {
            span: 0..0,
            custom_label: None,
        },
        origin: Some(directive_origin.clone()),
    }])
}

/// Find the matching `.endr` for a `.rept` or `.irp` block, handling nesting.
fn find_endr_block(
    lines: &[SourceLine],
    start: usize,
    directive_origin: &SourceOrigin,
) -> Result<(Vec<SourceLine>, usize), Vec<ExpandError>> {
    let mut depth = 1u32;
    let mut i = start;

    while i < lines.len() {
        let trimmed = lines[i].text.trim();
        if trimmed == ".endr" {
            depth -= 1;
            if depth == 0 {
                let body = lines[start..i].to_vec();
                return Ok((body, i));
            }
        } else if trimmed.starts_with(".rept") || trimmed.starts_with(".irp") {
            depth += 1;
        }
        i += 1;
    }

    Err(vec![ExpandError {
        error: CompileError::UnclosedRept {
            span: 0..0,
            custom_label: None,
        },
        origin: Some(directive_origin.clone()),
    }])
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{
            SbpfArch,
            astnode::ASTNode,
            parser::{Token, parse},
            preprocessor::preprocess,
        },
    };

    /// Expands and parses `src`, parses `expected` without expansion,
    /// and clears spans from both sets of nodes.
    fn expand_and_parse(src: &str, expected: &str) -> (Vec<ASTNode>, Vec<ASTNode>) {
        let expanded = preprocess(src, "test.s", None)
            .unwrap_or_else(|failure| panic!("preprocess failed: {:?}", failure.errors))
            .expanded_source;
        (nodes(&expanded), nodes(expected))
    }

    // Create AST nodes and clear their spans.
    fn nodes(program: &str) -> Vec<ASTNode> {
        let layout = parse(program, SbpfArch::default()).unwrap();
        let mut nodes = layout.code_section.get_nodes().clone();
        nodes.extend(layout.data_section.get_nodes().iter().cloned());
        nodes.iter_mut().for_each(strip_spans);
        nodes
    }

    // The same node can get a different span in each program and `==` would fail. Clear them.
    fn strip_spans(node: &mut ASTNode) {
        match node {
            ASTNode::Directive { directive } => {
                directive.span = 0..0;
                directive.args.iter_mut().for_each(strip_token_span);
            }
            ASTNode::GlobalDecl { global_decl } => global_decl.span = 0..0,
            ASTNode::EquDecl { equ_decl } => {
                equ_decl.span = 0..0;
                strip_token_span(&mut equ_decl.value);
            }
            ASTNode::ExternDecl { extern_decl } => {
                extern_decl.span = 0..0;
                extern_decl.args.iter_mut().for_each(strip_token_span);
            }
            ASTNode::RodataDecl { rodata_decl } => rodata_decl.span = 0..0,
            ASTNode::Label { label, .. } => label.span = 0..0,
            ASTNode::ROData { rodata, .. } => {
                rodata.span = 0..0;
                rodata.args.iter_mut().for_each(strip_token_span);
            }
            ASTNode::Instruction { instruction, .. } => instruction.span = 0..0,
        }
    }

    fn strip_token_span(token: &mut Token) {
        match token {
            Token::Directive(_, span)
            | Token::Identifier(_, span)
            | Token::ImmediateValue(_, span)
            | Token::StringLiteral(_, span)
            | Token::VectorLiteral(_, span) => *span = 0..0,
        }
    }

    #[test]
    fn test_first_token() {
        assert_eq!(first_token("MY_MACRO arg1, arg2"), Some("MY_MACRO"));
        assert_eq!(first_token("  MY_MACRO  "), Some("MY_MACRO"));
        assert_eq!(first_token(".globl entry"), None); // directive
        assert_eq!(first_token("# comment"), None);
        assert_eq!(first_token(""), None);
        assert_eq!(first_token("label:"), None);
        assert_eq!(first_token("label: MY_MACRO"), Some("MY_MACRO"));
    }

    #[test]
    fn test_split_args() {
        assert_eq!(split_args("a, b, c"), vec!["a", "b", "c"]);
        assert_eq!(split_args("r1, 42"), vec!["r1", "42"]);
        assert_eq!(
            split_args("\"hello, world\", 1"),
            vec!["\"hello, world\"", "1"]
        );
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(split_args("single"), vec!["single"]);
    }

    #[test]
    fn test_substitute_simple() {
        let mut bindings = HashMap::new();
        bindings.insert("reg".to_string(), "r1".to_string());
        bindings.insert("val".to_string(), "42".to_string());

        assert_eq!(
            substitute("    mov64 \\reg, \\val", &bindings, 0),
            "    mov64 r1, 42"
        );
    }

    #[test]
    fn test_substitute_unique_id() {
        let bindings = HashMap::new();
        assert_eq!(substitute("label_\\@:", &bindings, 5), "label_5:");
    }

    #[test]
    fn test_substitute_concatenation() {
        let mut bindings = HashMap::new();
        bindings.insert("msg".to_string(), "e1".to_string());

        assert_eq!(substitute("\\msg\\()_end", &bindings, 0), "e1_end");
    }

    #[test]
    fn test_substitute_escaped_backslash() {
        let bindings = HashMap::new();
        assert_eq!(substitute("\\\\n", &bindings, 0), "\\n");
    }

    #[test]
    fn test_simple_macro_expansion() {
        let src_code = "
            .macro NOP
                mov64 r0, 0
            .endm
            NOP
            ";

        let expected_program = "mov64 r0, 0";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_labels_before_macro_call() {
        let src_code = "
            .macro SET reg, val
                mov64 \\reg, \\val
            .endm
            start: SET r0, 5
            ";

        let expected_program = "start: mov64 r0, 5";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_split_labels() {
        // The slice after the labels must land on a char boundary.
        assert_eq!(
            split_labels("naïve: b: SET r1, 6"),
            ("naïve: b:", "SET r1, 6")
        );
    }

    #[test]
    fn test_macro_with_args() {
        let src_code = "
            .macro MOV dst, src
                mov64 \\dst, \\src
            .endm
            MOV r1, r2
            ";

        let expected_program = "mov64 r1, r2";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_macro_with_default() {
        let src_code = "
            .macro SET reg, val=0
                mov64 \\reg, \\val
            .endm
            SET r1
            SET r2, 42
            ";

        let expected_program = "
                mov64 r1, 0
                mov64 r2, 42
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_macro_unique_id() {
        let src_code = "
            .macro LOOP
            loop_\\@:
            .endm
            LOOP
            LOOP
            ";

        let expanded = preprocess(src_code, "test.s", None)
            .unwrap_or_else(|failure| panic!("preprocess failed: {:?}", failure.errors))
            .expanded_source;
        let result = nodes(&expanded);

        let labels: Vec<&str> = result
            .iter()
            .filter_map(|node| match node {
                ASTNode::Label { label, .. } => Some(label.name.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(labels.len(), 2);
        assert!(labels.iter().all(|name| {
            name.strip_prefix("loop_")
                .is_some_and(|id| id.parse::<u64>().is_ok())
        }));
        assert_ne!(labels[0], labels[1]);
    }

    #[test]
    fn test_macro_concatenation() {
        let src_code = "
            .macro DEF_STR name, text
            \\name:
                .ascii \\text
            \\name\\()_end:
                .ascii \\text
            .endm
            
            .rodata
            DEF_STR e1, \"error\"
            ";

        let expected_program = "
                .rodata
                e1:
                    .ascii \"error\"
                e1_end:
                    .ascii \"error\"
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_macro_expansion() {
        let src_code = "
            .macro INNER val
                mov64 r0, \\val
            .endm
            .macro OUTER val
            INNER \\val
            .endm
            OUTER 42
            ";

        let expected_program = "mov64 r0, 42";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_recursion_limit() {
        let src_code = "
            .macro FOREVER
            FOREVER
            .endm
            FOREVER
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(!errors.is_empty());
        assert!(matches!(
            &errors[0].error,
            CompileError::MacroRecursionLimit { .. }
        ));
        // Should have origin pointing to the invocation
        assert!(errors[0].origin.is_some());
    }

    #[test]
    fn test_wrong_arg_count() {
        let src_code = "
            .macro NEED_TWO a, b
                mov64 \\a, \\b
            .endm
            NEED_TWO r1
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(!errors.is_empty());
        assert!(matches!(
            &errors[0].error,
            CompileError::MacroArgCount {
                expected: 2,
                got: 1,
                ..
            }
        ));
        assert!(errors[0].origin.is_some());
        assert_eq!(errors[0].origin.as_ref().unwrap().line, 5);
    }

    #[test]
    fn test_vararg() {
        let src_code = "
            .macro LOG fmt, op, args:vararg
                .rodata
                    msg: .ascii \\fmt
                .text
                    \\op \\args
            .endm
            LOG \"hello\", mov64, r1, 0
            ";

        let expected_program = "
            .rodata
                msg: .ascii \"hello\"
            .text
                mov64 r1, 0
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_vararg_after_omitted_default() {
        let src_code = "
            .macro LOG level=0, args:vararg
                mov64 r1, \\level
            .endm
            LOG
            ";

        let expected_program = "mov64 r1, 0";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_rept() {
        let src_code = "
            .rept 3
            exit
            .endr
            ";

        let expected_program = "
                exit
                exit
                exit
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_eval_rept_count() {
        assert_eq!(eval_rept_count("3"), Some(3));
        assert_eq!(eval_rept_count("0x10"), Some(16));
        assert_eq!(eval_rept_count("1_000"), Some(1000));
        assert_eq!(eval_rept_count("2 * 4"), Some(8));
        assert_eq!(eval_rept_count("(1 + 2) * 2"), Some(6));
        assert_eq!(eval_rept_count("4 - 1"), Some(3));
        assert_eq!(eval_rept_count("6 / 2"), Some(3));
        assert_eq!(eval_rept_count("2 + 3 * 4"), Some(14));
        assert_eq!(eval_rept_count("20 - 6 / 2"), Some(17));
        assert_eq!(eval_rept_count("10 - 3 - 2"), Some(5));
        assert_eq!(eval_rept_count("100 / 10 / 5"), Some(2));
        assert_eq!(eval_rept_count("2 - 4"), None); // negative
        assert_eq!(eval_rept_count("1 / 0"), None);
        assert_eq!(eval_rept_count("foo"), None);
        assert_eq!(eval_rept_count("2 +"), None);
        assert_eq!(eval_rept_count("(1"), None);
    }

    #[test]
    fn test_rept_expression_from_macro_param() {
        let src_code = "
            .macro FILL num
                .rept \\num + 1
                    exit
                .endr
            .endm
            FILL 2
            ";

        let expected_program = "
            exit
            exit
            exit";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_rept_invalid_count() {
        let src_code = "
            .rept foo
                nop
            .endr
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(
            &errors[0].error,
            CompileError::InvalidReptCount { value, .. } if value == "foo"
        ));
    }

    #[test]
    fn test_eval_if_condition() {
        assert_eq!(eval_if_condition("1"), Some(true));
        assert_eq!(eval_if_condition("0"), Some(false));
        assert_eq!(eval_if_condition("2 - 2"), Some(false));
        assert_eq!(eval_if_condition("3 == 3"), Some(true));
        assert_eq!(eval_if_condition("3 != 3"), Some(false));
        assert_eq!(eval_if_condition("2 < 3"), Some(true));
        assert_eq!(eval_if_condition("2 >= 3"), Some(false));
        assert_eq!(eval_if_condition("0x10 <= 16"), Some(true));
        assert_eq!(eval_if_condition("2 + 3 * 4 == 14"), Some(true));
        assert_eq!(eval_if_condition("foo"), None);
        assert_eq!(eval_if_condition("1 == foo"), None);
    }

    #[test]
    fn test_if_true_branch() {
        let src_code = "
            .if 1
                mov64 r0, 1
            .else
                mov64 r0, 2
            .endif
            ";

        let expected_program = "mov64 r0, 1";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_if_false_branch() {
        let src_code = "
            .if 2 > 3
                mov64 r0, 1
            .else
                mov64 r0, 2
            .endif
            ";

        let expected_program = "mov64 r0, 2";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_if_false_no_else() {
        let src_code = "
            .if 0
                mov64 r0, 1
            .endif
            ";

        let expected_program = "";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_if() {
        let src_code = "
            .if 1
                .if 0
                    mov64 r0, 1
                .else
                    mov64 r0, 2
                .endif
            .else
                mov64 r0, 3
            .endif
            ";

        let expected_program = "mov64 r0, 2";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_inactive_macro_does_not_shadow_instruction() {
        let src = r"
            .if 0
                .macro add64 dst, value
                    mov64 \dst, 99
                .endm
            .endif
            mov64 r0, 0
            add64 r0, 1
            exit
        ";

        let (result, expected) = expand_and_parse(src, "mov64 r0, 0\nadd64 r0, 1\nexit");
        assert_eq!(result, expected);
    }

    #[test]
    fn test_forward_call_uses_only_active_macro_definition() {
        let src = r"
            SET r0
            .if 2 - 2
                .if 1
                    .macro SET dst
                        mov64 \dst, 99
                    .endm
                .endif
            .else
                .macro SET dst
                    mov64 \dst, 1
                .endm
            .endif
        ";

        let (result, expected) = expand_and_parse(src, "mov64 r0, 1");
        assert_eq!(result, expected);
    }

    #[test]
    fn test_inactive_else_skips_macro_definition() {
        let src = "
            .if 1
                .macro SET
                    mov64 r0, 1
                .endm
            .else
                .macro SET
                    mov64 r0, 99
                .endm
            .endif
            SET
        ";

        let (result, expected) = expand_and_parse(src, "mov64 r0, 1");
        assert_eq!(result, expected);
    }

    #[test]
    fn test_macro_definition_guarded_by_irp_variable() {
        let body = r"
            .if \flag
                .macro add64 dst, value
                    mov64 \dst, 99
                .endm
            .endif
        ";
        for (prefix, suffix, expected) in [
            (".irp flag, 0", ".endr", "add64 r0, 1"),
            (".irp flag, 1, 0, 1", ".endr", "mov64 r0, 99"),
            (".irp flag, 0\n.irp flag, 1", ".endr\n.endr", "add64 r0, 1"),
        ] {
            let src = format!("{prefix}\n{body}\n{suffix}\nadd64 r0, 1");
            let (result, expected) = expand_and_parse(&src, expected);
            assert_eq!(result, expected, "{src}");
        }
    }

    #[test]
    fn test_if_from_macro_param() {
        let src_code = "
            .macro SET_OR_NOP val
                .if \\val == 0
                    mov64 r0, 0
                .else
                    mov64 r0, \\val
                .endif
            .endm
            SET_OR_NOP 0
            SET_OR_NOP 5
            ";

        let expected_program = "
                    mov64 r0, 0
                    mov64 r0, 5
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_if_inside_irp() {
        let src_code = "
            .irp v, 0, 1, 2
                .if \\v != 1
                    mov64 r0, \\v
                .endif
            .endr
            ";

        let expected_program = "
                    mov64 r0, 0
                    mov64 r0, 2
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_rept_inside_if() {
        let src_code = "
            .if 1
                .rept 2
                    exit
                .endr
            .endif
            ";

        let expected_program = "
                    exit
                    exit
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_unclosed_if() {
        let src_code = "
            .if 1
                nop
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(&errors[0].error, CompileError::UnclosedIf { .. }));
        assert_eq!(errors[0].origin.as_ref().unwrap().line, 2);
    }

    #[test]
    fn test_invalid_if_condition() {
        let src_code = "
            .if foo
                nop
            .endif
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(
            &errors[0].error,
            CompileError::InvalidIfCondition { value, .. } if value == "foo"
        ));
    }

    #[test]
    fn test_stray_else() {
        let src_code = "
                nop
            .else
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(&errors[0].error, CompileError::StrayElse { .. }));
        assert_eq!(errors[0].origin.as_ref().unwrap().line, 3);
    }

    #[test]
    fn test_stray_endif() {
        let src_code = ".endif";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(&errors[0].error, CompileError::StrayEndif { .. }));
        assert_eq!(errors[0].origin.as_ref().unwrap().line, 1);
    }

    #[test]
    fn test_duplicate_else() {
        let src_code = "
            .if 1
                nop
            .else
            .else
            .endif
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(
            &errors[0].error,
            CompileError::DuplicateElse { .. }
        ));
        assert_eq!(errors[0].origin.as_ref().unwrap().line, 5);
    }

    #[test]
    fn test_rept_zero() {
        let src_code = "
            .rept 0
                nop
            .endr
            ";

        let expected_program = "";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_irp() {
        let src_code = "
            .irp reg, r1, r2, r3
                mov64 \\reg, 0
            .endr
            ";

        let expected_program = "
                mov64 r1, 0
                mov64 r2, 0
                mov64 r3, 0
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_rept() {
        let src_code = "
            .rept 2
                .rept 3
                    mov64 r1, 0x1
                .endr
            .endr
            ";

        let expected_program = "
                    mov64 r1, 0x1
                    mov64 r1, 0x1
                    mov64 r1, 0x1
                    mov64 r1, 0x1
                    mov64 r1, 0x1
                    mov64 r1, 0x1
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_irp() {
        let src_code = "
            .irp reg, r1, r2
                .irp val, 0x1, 0x2
                    mov64 \\reg, \\val
                .endr
            .endr
            ";

        let expected_program = "
                    mov64 r1, 0x1
                    mov64 r1, 0x2
                    mov64 r2, 0x1
                    mov64 r2, 0x2
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_rept_inside_irp() {
        let src_code = "
            .irp r, r1, r2
                .rept 2
                    mov64 \\r, 0x1
                .endr
            .endr
            ";

        let expected_program = "
                    mov64 r1, 0x1
                    mov64 r1, 0x1
                    mov64 r2, 0x1
                    mov64 r2, 0x1
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_irp_inside_rept() {
        let src_code = "
            .rept 2
                .irp r, r1, r2
                    mov64 \\r, 0x1
                .endr
            .endr
            ";

        let expected_program = "
                    mov64 r1, 0x1
                    mov64 r2, 0x1
                    mov64 r1, 0x1
                    mov64 r2, 0x1
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_rept_count_from_macro_param() {
        let src_code = "
            .macro TEST num
                .rept \\num
                    mov64 r1, 0x123
                .endr
            .endm
            TEST 3
            ";

        let expected_program = "
                    mov64 r1, 0x123
                    mov64 r1, 0x123
                    mov64 r1, 0x123
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_irp_values_from_macro_vararg() {
        let src_code = "
            .macro LOAD regs:vararg
                .irp r, \\regs
                    mov64 \\r, 0x1
                .endr
            .endm
            LOAD r1, r2, r3
            ";

        let expected_program = "
                    mov64 r1, 0x1
                    mov64 r2, 0x1
                    mov64 r3, 0x1
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_unclosed_rept() {
        let src_code = "
            .rept 3
                nop
            ";

        let errors = preprocess(src_code, "test.s", None).err().unwrap().errors;
        assert!(matches!(
            &errors[0].error,
            CompileError::UnclosedRept { .. }
        ));
        assert!(errors[0].origin.is_some());
    }

    #[test]
    fn test_full_example_from_spec() {
        let src_code = "
            .macro DEF_STR name, text
            \\name:
                .ascii \\text
            \\name\\()_end:
            .endm

            .macro RETURN_ERR code, msg
                .text
                lddw r0, \\code
                lddw r1, \\msg
                lddw r2, \\msg\\()_end - \\msg
                call sol_log_
                exit
            .endm

            .rodata
            DEF_STR e1, \"error\"

            RETURN_ERR 1, e1
            ";

        let expected_program = "
            .rodata
            e1:
                .ascii \"error\"
            e1_end:
            
            .text
                lddw r0, 1
                lddw r1, e1
                lddw r2, e1_end - e1
                call sol_log_
                exit
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }

    #[test]
    fn test_passthrough_no_macros() {
        let src_code = "
            .globl entrypoint
            entrypoint:
                mov64 r1, 42
                exit
            ";

        let expected_program = "
            .globl entrypoint
            entrypoint:
                mov64 r1, 42
                exit
            ";

        let (result, expected) = expand_and_parse(src_code, expected_program);

        assert_eq!(result, expected);
    }
}
