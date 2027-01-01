use {
    super::{
        ParseContext, Rule, Token,
        common::{fold_binary_ops, parse_number},
    },
    crate::{
        ast::AST,
        astnode::{ASTNode, ExternDecl, GlobalDecl, ROData, RodataDecl},
        errors::CompileError,
    },
    pest::iterators::Pair,
    sbpf_common::inst_param::Number,
    std::collections::HashMap,
};

pub fn process_directive_statement(pair: Pair<Rule>, ctx: &mut ParseContext) {
    for directive_inner_pair in pair.into_inner() {
        process_directive_inner(directive_inner_pair, ctx);
    }
}

pub fn process_directive_inner(pair: Pair<Rule>, ctx: &mut ParseContext) {
    let pair_clone = pair.clone();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::directive_globl => {
                let span = inner.as_span();
                for globl_inner in inner.into_inner() {
                    if globl_inner.as_rule() == Rule::globl_symbol {
                        let entry_label = globl_inner.as_str().to_string();
                        ctx.ast.nodes.push(ASTNode::GlobalDecl {
                            global_decl: GlobalDecl {
                                entry_label,
                                span: span.start()..span.end(),
                            },
                        });
                    }
                }
            }
            Rule::directive_extern => {
                let span = inner.as_span();
                let mut symbols = Vec::new();
                for extern_inner in inner.into_inner() {
                    if extern_inner.as_rule() == Rule::symbol {
                        let symbol_span = extern_inner.as_span();
                        symbols.push(Token::Identifier(
                            extern_inner.as_str().to_string(),
                            symbol_span.start()..symbol_span.end(),
                        ));
                    }
                }
                ctx.ast.nodes.push(ASTNode::ExternDecl {
                    extern_decl: ExternDecl {
                        args: symbols,
                        span: span.start()..span.end(),
                    },
                });
            }
            Rule::directive_equ => {
                let mut ident = None;
                let mut value = None;

                for equ_inner in inner.into_inner() {
                    match equ_inner.as_rule() {
                        Rule::identifier => {
                            ident = Some(equ_inner.as_str().to_string());
                        }
                        Rule::expression => match eval_expression(equ_inner, ctx.const_map) {
                            Ok(v) => value = Some(v),
                            Err(e) => ctx.errors.push(e),
                        },
                        _ => {}
                    }
                }

                if let (Some(name), Some(val)) = (ident, value) {
                    ctx.const_map.insert(name, val);
                }
            }
            Rule::directive_section => {
                // A section switch ends a bare label's chance to name the
                // next data directive; the label stays at its own offset.
                ctx.pending_rodata_label = None;
                let section_name = inner.as_str().trim_start_matches('.');
                match section_name {
                    "text" => ctx.rodata_phase = false,
                    "rodata" => {
                        ctx.rodata_phase = true;
                        let span = inner.as_span();
                        ctx.ast.nodes.push(ASTNode::RodataDecl {
                            rodata_decl: RodataDecl {
                                span: span.start()..span.end(),
                            },
                        });
                    }
                    _ => {}
                }
            }
            // Data directives (.ascii, .byte, etc.) — handle as rodata if
            // we're in the rodata phase and there's a pending label.
            Rule::directive_ascii
            | Rule::directive_byte
            | Rule::directive_short
            | Rule::directive_word
            | Rule::directive_int
            | Rule::directive_long
            | Rule::directive_quad => {
                // Only attach a pending label at its own offset. If other
                // data has been laid out since, the label is an end label
                // for that earlier data and must not move to this line.
                let pending = if ctx.rodata_phase {
                    ctx.pending_rodata_label
                        .take()
                        .filter(|(_, _, offset)| *offset == ctx.rodata_offset)
                } else {
                    None
                };
                if let Some((label_name, label_span, _)) = pending {
                    match process_rodata_directive(
                        label_name,
                        label_span,
                        pair_clone,
                        ctx.ast,
                        ctx.rodata_offset,
                    ) {
                        Ok(rodata) => {
                            let size = rodata.get_size();
                            // The data node now carries the label's name.
                            ctx.ast.rodata_nodes.retain(|node| {
                                !matches!(node, ASTNode::Label { label, .. }
                                    if label.name == rodata.name)
                            });
                            ctx.ast.rodata_nodes.push(ASTNode::ROData {
                                rodata,
                                offset: ctx.rodata_offset,
                            });
                            ctx.rodata_offset += size;
                        }
                        Err(e) => ctx.errors.push(e),
                    }
                    return;
                }
            }
            _ => {}
        }
    }
}

pub fn process_rodata_directive(
    label_name: String,
    label_span: std::ops::Range<usize>,
    pair: Pair<Rule>,
    ast: &mut AST,
    rodata_offset: u64,
) -> Result<ROData, CompileError> {
    let inner_pair = if pair.as_rule() == Rule::directive_inner {
        pair
    } else {
        pair.into_inner()
            .next()
            .ok_or_else(|| CompileError::ParseError {
                error: "No directive content found".to_string(),
                span: label_span.clone(),
                custom_label: None,
            })?
    };

    for inner in inner_pair.into_inner() {
        let directive_span = inner.as_span();

        match inner.as_rule() {
            Rule::directive_ascii => {
                for ascii_inner in inner.into_inner() {
                    if ascii_inner.as_rule() == Rule::string_literal {
                        for content_inner in ascii_inner.into_inner() {
                            if content_inner.as_rule() == Rule::string_content {
                                let content = content_inner.as_str().to_string();
                                let content_span = content_inner.as_span();
                                return Ok(ROData {
                                    name: label_name,
                                    args: vec![
                                        Token::Directive(
                                            "ascii".to_string(),
                                            directive_span.start()..directive_span.end(),
                                        ),
                                        Token::StringLiteral(
                                            content,
                                            content_span.start()..content_span.end(),
                                        ),
                                    ],
                                    span: label_span,
                                });
                            }
                        }
                    }
                }
            }
            Rule::directive_byte
            | Rule::directive_short
            | Rule::directive_word
            | Rule::directive_int
            | Rule::directive_long
            | Rule::directive_quad => {
                let directive_name = match inner.as_rule() {
                    Rule::directive_byte => "byte",
                    Rule::directive_short => "short",
                    Rule::directive_word => "word",
                    Rule::directive_int => "int",
                    Rule::directive_long => "long",
                    Rule::directive_quad => "quad",
                    _ => "byte",
                };

                let mut values = Vec::new();
                for operand in inner.into_inner() {
                    match operand.as_rule() {
                        Rule::number => values.push(parse_number(operand)?),
                        Rule::symbol if directive_name == "quad" => {
                            // Add rodata relocation to AST
                            ast.add_rodata_relocation(
                                rodata_offset + values.len() as u64 * 8,
                                operand.as_str().to_string(),
                            );
                            // Placeholder value which will be resolved later
                            values.push(Number::Int(0));
                        }
                        _ => {}
                    }
                }

                let values_span = directive_span.start()..directive_span.end();
                let rodata = ROData {
                    name: label_name,
                    args: vec![
                        Token::Directive(
                            directive_name.to_string(),
                            directive_span.start()..directive_span.end(),
                        ),
                        Token::VectorLiteral(values, values_span),
                    ],
                    span: label_span,
                };
                rodata.verify()?;
                return Ok(rodata);
            }
            _ => {}
        }
    }

    Err(CompileError::InvalidRodataDecl {
        span: label_span,
        custom_label: None,
    })
}

fn eval_expression(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
) -> Result<Number, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    let mut terms = Vec::new();
    let mut ops = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::term => {
                let val = eval_term(inner, const_map)?;
                terms.push(val);
            }
            Rule::bin_op => {
                ops.push(inner.as_str());
            }
            _ => {}
        }
    }

    fold_binary_ops(terms, &ops, span_range)
}

fn eval_term(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
) -> Result<Number, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::expression => {
                return eval_expression(inner, const_map);
            }
            Rule::number => {
                return parse_number(inner);
            }
            Rule::symbol => {
                let name = inner.as_str().to_string();
                if let Some(value) = const_map.get(&name) {
                    return Ok(value.clone());
                }
                return Err(CompileError::ParseError {
                    error: format!("Undefined constant: {}", name),
                    span: inner.as_span().start()..inner.as_span().end(),
                    custom_label: None,
                });
            }
            _ => {}
        }
    }

    Err(CompileError::ParseError {
        error: "Invalid term".to_string(),
        span: span_range,
        custom_label: None,
    })
}
