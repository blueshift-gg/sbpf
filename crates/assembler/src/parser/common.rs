use {
    super::{Rule, Section},
    crate::{SbpfArch, errors::CompileError},
    either::Either,
    pest::iterators::Pair,
    sbpf_common::{
        inst_param::{Number, Register},
        instruction::Instruction,
        opcode::Opcode,
    },
    std::{collections::HashMap, ops::Range},
};

// Shared parse functions.

pub fn parse_register(pair: Pair<Rule>) -> Result<Register, CompileError> {
    let reg_str = pair.as_str();
    let span = pair.as_span();

    if let Ok(n) = reg_str[1..].parse::<u8>() {
        Ok(Register { n })
    } else {
        Err(CompileError::InvalidRegister {
            register: reg_str.to_string(),
            span: span.start()..span.end(),
            custom_label: None,
        })
    }
}

pub(crate) fn parse_operand(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
    label_offset_map: &HashMap<String, (Number, Section)>,
) -> Result<Either<String, Number>, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    // operand = { expression }, so unwrap the inner expression
    let expr = pair
        .into_inner()
        .next()
        .ok_or_else(|| CompileError::ParseError {
            error: "Invalid operand".to_string(),
            span: span_range.clone(),
            custom_label: None,
        })?;

    eval_operand_expression(expr, const_map, label_offset_map)
}

/// Evaluate an expression used as an instruction operand.
///
/// Bare labels are resolved after layout. In arithmetic, section bases must
/// cancel so the resulting operand can be encoded as a constant.
fn eval_operand_expression(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
    label_offset_map: &HashMap<String, (Number, Section)>,
) -> Result<Either<String, Number>, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    let mut parts = pair.clone().into_inner();
    if let Some(term) = parts.next()
        && parts.next().is_none()
        && term.as_rule() == Rule::term
        && let Some(symbol) = term.into_inner().next()
        && symbol.as_rule() == Rule::symbol
    {
        let name = symbol.as_str();
        return Ok(match const_map.get(name) {
            Some(value) => Either::Right(value.clone()),
            None => Either::Left(name.to_owned()),
        });
    }

    let value = eval_arithmetic_expression(pair, const_map, label_offset_map)?;
    if value.base.is_some() {
        return Err(CompileError::ArithmeticError {
            error: "Label arithmetic must evaluate to a constant. Use a bare label with lddw to \
                    load an address."
                .to_string(),
            span: span_range,
            custom_label: None,
        });
    }
    Ok(Either::Right(value.number))
}

// A label contributes both its numeric offset and its section's unknown base.
struct OperandValue<'a> {
    number: Number,
    base: Option<SectionBase<'a>>,
}

struct SectionBase<'a> {
    label: &'a str,
    section: Section,
    coefficient: isize,
}

impl From<Number> for OperandValue<'_> {
    fn from(number: Number) -> Self {
        Self { number, base: None }
    }
}

fn eval_arithmetic_expression<'a>(
    pair: Pair<'a, Rule>,
    const_map: &HashMap<String, Number>,
    label_offset_map: &HashMap<String, (Number, Section)>,
) -> Result<OperandValue<'a>, CompileError> {
    let span = pair.as_span();
    let span = span.start()..span.end();
    let mut terms = Vec::new();
    let mut ops = Vec::new();
    let mut base: Option<SectionBase<'a>> = None;
    let mut parts = pair.into_inner();
    while let Some(term) = parts.next() {
        let value = eval_operand_term(term, const_map, label_offset_map)?;
        let next_op = parts.next().map(|op| op.as_str());
        if let Some(mut term_base) = value.base {
            let previous_op = ops.last().copied();
            // A term in a product must already be independent of section bases.
            if matches!(previous_op, Some("*" | "/")) || matches!(next_op, Some("*" | "/")) {
                return Err(CompileError::ArithmeticError {
                    error: "Multiplication and division require constant operands".to_string(),
                    span,
                    custom_label: None,
                });
            }
            if previous_op == Some("-") {
                term_base.coefficient = -term_base.coefficient;
            }
            if let Some(accumulated) = &base {
                if accumulated.section != term_base.section {
                    return Err(CompileError::CrossSectionArithmetic {
                        label1: accumulated.label.to_owned(),
                        label2: term_base.label.to_owned(),
                        span,
                        custom_label: None,
                    });
                }
                term_base.coefficient += accumulated.coefficient;
                term_base.label = accumulated.label;
            }
            base = (term_base.coefficient != 0).then_some(term_base);
        }
        terms.push(value.number);
        ops.extend(next_op);
    }

    let number = fold_binary_ops(terms, &ops, span)?;
    Ok(OperandValue { number, base })
}

/// Fold `terms[0] ops[0] terms[1] ...` into one value. `*` and `/` bind tighter
/// than `+` and `-`, and operators of equal precedence fold left to right.
pub(crate) fn fold_binary_ops(
    terms: Vec<Number>,
    ops: &[&str],
    span: Range<usize>,
) -> Result<Number, CompileError> {
    let mut terms = terms.into_iter();
    let mut product = terms.next().ok_or_else(|| CompileError::ParseError {
        error: "Invalid expression".to_string(),
        span: span.clone(),
        custom_label: None,
    })?;
    // The left side of a pending `+` or `-`, folded once the `*`/`/` run on its
    // right side is done.
    let mut sum: Option<(Number, &str)> = None;

    for (op, rhs) in ops.iter().copied().zip(terms) {
        if matches!(op, "*" | "/") {
            product = apply_binary_op(op, &product, &rhs, &span)?;
        } else {
            let lhs = match sum.take() {
                Some((lhs, sum_op)) => apply_binary_op(sum_op, &lhs, &product, &span)?,
                None => product,
            };
            sum = Some((lhs, op));
            product = rhs;
        }
    }

    match sum {
        Some((lhs, op)) => apply_binary_op(op, &lhs, &product, &span),
        None => Ok(product),
    }
}

fn apply_binary_op(
    op: &str,
    lhs: &Number,
    rhs: &Number,
    span: &Range<usize>,
) -> Result<Number, CompileError> {
    let folded = match op {
        "+" => lhs.checked_add(rhs),
        "-" => lhs.checked_sub(rhs),
        "*" => lhs.checked_mul(rhs),
        "/" => lhs.checked_div(rhs),
        _ => Some(lhs.clone()),
    };
    folded.ok_or_else(|| {
        let detail = if op == "/" && rhs.to_i64() == 0 {
            "division by zero in constant expression".to_string()
        } else {
            format!("arithmetic overflow in constant expression ('{op}')")
        };
        CompileError::ArithmeticError {
            error: detail,
            span: span.clone(),
            custom_label: None,
        }
    })
}

fn eval_operand_term<'a>(
    pair: Pair<'a, Rule>,
    const_map: &HashMap<String, Number>,
    label_offset_map: &HashMap<String, (Number, Section)>,
) -> Result<OperandValue<'a>, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::expression => {
                return eval_arithmetic_expression(inner, const_map, label_offset_map);
            }
            Rule::number => {
                return parse_number(inner).map(OperandValue::from);
            }
            Rule::symbol => {
                let name = inner.as_str();
                if let Some(value) = const_map.get(name) {
                    return Ok(value.clone().into());
                }
                if let Some((value, section)) = label_offset_map.get(name) {
                    return Ok(OperandValue {
                        number: value.clone(),
                        base: Some(SectionBase {
                            label: name,
                            section: *section,
                            coefficient: 1,
                        }),
                    });
                }
                return Err(CompileError::ParseError {
                    error: format!("Undefined symbol '{}' in arithmetic expression", name),
                    span: inner.as_span().start()..inner.as_span().end(),
                    custom_label: None,
                });
            }
            _ => {}
        }
    }

    Err(CompileError::ParseError {
        error: "Invalid term in expression".to_string(),
        span: span_range,
        custom_label: None,
    })
}

pub fn parse_jump_target(
    pair: Pair<Rule>,
    _const_map: &HashMap<String, Number>,
) -> Result<Either<String, i16>, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::symbol | Rule::numeric_label_ref => {
                return Ok(Either::Left(inner.as_str().to_string()));
            }
            Rule::number | Rule::signed_number => {
                let num = parse_number(inner)?;
                return offset_to_i16(num.to_i64().into(), span_range).map(Either::Right);
            }
            _ => {}
        }
    }

    Err(CompileError::ParseError {
        error: "Invalid jump target".to_string(),
        span: span_range,
        custom_label: None,
    })
}

/// Rejects an offset the 16-bit `off` field would truncate.
fn offset_to_i16(value: i128, span: std::ops::Range<usize>) -> Result<i16, CompileError> {
    i16::try_from(value).map_err(|_| CompileError::BytecodeError {
        error: format!("offset {value} is outside {}..={}", i16::MIN, i16::MAX),
        span,
        custom_label: Some("Out of range offset".to_string()),
    })
}

pub fn parse_memory_ref(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
) -> Result<(Register, Either<String, i16>), CompileError> {
    let span = pair.as_span();
    let mut reg = None;
    let mut accumulated_offset: i128 = 0;
    let mut unresolved_symbol: Option<String> = None;
    let mut sign: i128 = 1;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::register => {
                reg = Some(parse_register(inner)?);
            }
            Rule::memory_op => {
                sign = if inner.as_str() == "+" { 1 } else { -1 };
            }
            Rule::memory_offset => {
                for offset_inner in inner.into_inner() {
                    match offset_inner.as_rule() {
                        Rule::number => {
                            let num = parse_number(offset_inner)?;
                            accumulated_offset += sign * i128::from(num.to_i64());
                        }
                        Rule::symbol => {
                            let name = offset_inner.as_str().to_string();
                            if let Some(value) = const_map.get(&name) {
                                accumulated_offset += sign * i128::from(value.to_i64());
                            } else if unresolved_symbol.is_none() {
                                unresolved_symbol = Some(name);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let offset = if let Some(sym) = unresolved_symbol {
        Either::Left(sym)
    } else {
        Either::Right(offset_to_i16(accumulated_offset, span.start()..span.end())?)
    };

    Ok((reg.unwrap_or(Register { n: 0 }), offset))
}

pub fn parse_number(pair: Pair<Rule>) -> Result<Number, CompileError> {
    let span = pair.as_span();
    let span_range = span.start()..span.end();
    let raw = pair.as_str();
    let number_str = raw.strip_prefix('+').unwrap_or(raw).replace('_', "");

    // Try parsing as i64 first
    if let Ok(value) = number_str.parse::<i64>() {
        return Ok(Number::Int(value));
    }

    let (negative, magnitude) = match number_str.strip_prefix('-') {
        Some(magnitude) => (true, magnitude),
        None => (false, number_str.as_str()),
    };

    if let Some(hex) = magnitude.strip_prefix("0x")
        && let Ok(value) = u64::from_str_radix(hex, 16)
    {
        if !negative {
            return Ok(Number::Addr(value as i64));
        }
        if let Ok(value) = i64::try_from(-i128::from(value)) {
            return Ok(Number::Addr(value));
        }
    }

    Err(CompileError::InvalidNumber {
        number: number_str,
        span: span_range,
        custom_label: None,
    })
}

// Shared process functions.

pub fn process_exit(span: std::ops::Range<usize>) -> Result<Instruction, CompileError> {
    Ok(Instruction {
        opcode: Opcode::Exit,
        dst: None,
        src: None,
        off: None,
        imm: None,
        span,
    })
}

pub(crate) fn process_lddw(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
    label_offset_map: &HashMap<String, (Number, Section)>,
    span: std::ops::Range<usize>,
) -> Result<Instruction, CompileError> {
    let mut dst = None;
    let mut imm = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::register => dst = Some(parse_register(inner)?),
            Rule::operand => imm = Some(parse_operand(inner, const_map, label_offset_map)?),
            _ => {}
        }
    }

    Ok(Instruction {
        opcode: Opcode::Lddw,
        dst,
        src: None,
        off: None,
        imm,
        span,
    })
}

pub fn process_endian(
    pair: Pair<Rule>,
    span: std::ops::Range<usize>,
) -> Result<Instruction, CompileError> {
    let mut opcode = None;
    let mut dst = None;
    let mut imm = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::endian_op => {
                let op_str = inner.as_str();
                let inner_span = inner.as_span();
                // Extract opcode and size from instruction (example: "be16" = be opcode, 16 bits)
                let (opc, size) = if let Some(size_str) = op_str.strip_prefix("be") {
                    let size = size_str
                        .parse::<i64>()
                        .map_err(|_| CompileError::ParseError {
                            error: format!("Invalid endian size in '{}'", op_str),
                            span: inner_span.start()..inner_span.end(),
                            custom_label: None,
                        })?;
                    (Opcode::Be, size)
                } else if let Some(size_str) = op_str.strip_prefix("le") {
                    let size = size_str
                        .parse::<i64>()
                        .map_err(|_| CompileError::ParseError {
                            error: format!("Invalid endian size in '{}'", op_str),
                            span: inner_span.start()..inner_span.end(),
                            custom_label: None,
                        })?;
                    (Opcode::Le, size)
                } else {
                    return Err(CompileError::ParseError {
                        error: format!("Invalid endian operation '{}'", op_str),
                        span: inner_span.start()..inner_span.end(),
                        custom_label: None,
                    });
                };
                opcode = Some(opc);
                imm = Some(Either::Right(Number::Int(size)));
            }
            Rule::register => dst = Some(parse_register(inner)?),
            _ => {}
        }
    }

    Ok(Instruction {
        opcode: opcode.unwrap_or(Opcode::Exit),
        dst,
        src: None,
        off: None,
        imm,
        span,
    })
}

pub fn process_call(
    pair: Pair<Rule>,
    const_map: &HashMap<String, Number>,
    span: std::ops::Range<usize>,
) -> Result<Instruction, CompileError> {
    let mut imm = None;

    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::symbol {
            if let Some(symbol) = const_map.get(inner.as_str()) {
                imm = Some(Either::Right(symbol.to_owned()));
            } else {
                imm = Some(Either::Left(inner.as_str().to_string()));
            }
        }
    }

    Ok(Instruction {
        opcode: Opcode::Call,
        dst: None,
        src: None,
        off: None,
        imm,
        span,
    })
}

pub fn process_callx(
    pair: Pair<Rule>,
    span: std::ops::Range<usize>,
) -> Result<Instruction, CompileError> {
    let mut dst = None;

    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::register {
            dst = Some(parse_register(inner)?);
        }
    }

    Ok(Instruction {
        opcode: Opcode::Callx,
        dst,
        src: None,
        off: None,
        imm: None,
        span,
    })
}

pub(crate) fn check_arch_v3(pair: &Pair<Rule>, arch: SbpfArch) -> Result<(), CompileError> {
    if arch.is_v3() {
        return Ok(());
    }

    if let Some(inner) = pair.clone().into_inner().next() {
        let span = inner.as_span();
        return Err(CompileError::ParseError {
            error: format!("instruction '{}' requires arch v3", inner.as_str()),
            span: span.start()..span.end(),
            custom_label: None,
        });
    }

    Ok(())
}
