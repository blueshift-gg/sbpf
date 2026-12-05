use {
    crate::{errors::SBPFError, inst_param::Number, instruction::Instruction},
    either::Either,
};

/// Rejects an immediate the 32-bit `imm` field would truncate or reinterpret.
fn validate_immediate_range(inst: &Instruction) -> Result<(), SBPFError> {
    let Some(Either::Right(imm)) = &inst.imm else {
        return Ok(());
    };

    let value = imm.to_i64();

    // The immediates 32-bit `imm` field holds as written. The VM sign-extends
    // 64-bit immediates, so `0xffffffff` would run as -1; `lddw` carries wider constants.
    if i32::try_from(value).is_ok() {
        return Ok(());
    }

    Err(SBPFError::BytecodeError {
        error: format!("{} immediate {value} does not fit in an i32", inst.opcode),
        span: inst.span.clone(),
        custom_label: Some("Out of range immediate".to_string()),
    })
}

pub fn validate_load_immediate(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, None, Some(_imm)) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_load_memory(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), Some(_src), Some(_off), None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register, source register, and offset",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_store_immediate(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, Some(_off), Some(_imm)) => validate_immediate_range(inst),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register, offset, and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_store_register(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), Some(_src), Some(_off), None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register, source register, and offset",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_unary(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, None, None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register only",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_endian(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, None, Some(imm)) => {
            let valid_bits = matches!(
                imm,
                either::Either::Right(Number::Int(bits)) if *bits == 16 || *bits == 32 || *bits == 64
            );

            if valid_bits {
                Ok(())
            } else {
                Err(SBPFError::BytecodeError {
                    error: format!(
                        "{} instruction requires immediate value of 16, 32, or 64",
                        inst.opcode
                    ),
                    span: inst.span.clone(),
                    custom_label: None,
                })
            }
        }
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

/// SBPF v0/v3 has no signed `div`/`mod` encoding: the BPF v4 `off = 1` marker
/// must be expanded away before the instruction is encoded.
fn signed_div_or_mod_error(inst: &Instruction) -> SBPFError {
    SBPFError::BytecodeError {
        error: format!(
            "signed {} (off = 1) has no SBPF encoding and must be expanded before encoding",
            inst.opcode
        ),
        span: inst.span.clone(),
        custom_label: Some("Unexpanded signed division".to_string()),
    }
}

pub fn validate_binary_immediate(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, None, Some(_imm)) => validate_immediate_range(inst),
        _ if inst.is_signed_div_or_mod() => Err(signed_div_or_mod_error(inst)),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_binary_register(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), Some(_src), None, None) => Ok(()),
        _ if inst.is_signed_div_or_mod() => Err(signed_div_or_mod_error(inst)),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register and source register",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_jump(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (None, None, Some(_off), None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!("{} instruction requires offset only", inst.opcode),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_jump_immediate(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, Some(_off), Some(_imm)) => validate_immediate_range(inst),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register, offset and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_jump_register(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), Some(_src), Some(_off), None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register, source register, and offset",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_call_immediate(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (None, Some(_src), None, Some(_imm)) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires source register and immediate value",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_call_register(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (Some(_dst), None, None, None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!(
                "{} instruction requires destination register only",
                inst.opcode
            ),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

pub fn validate_exit(inst: &Instruction) -> Result<(), SBPFError> {
    match (&inst.dst, &inst.src, &inst.off, &inst.imm) {
        (None, None, None, None) => Ok(()),
        _ => Err(SBPFError::BytecodeError {
            error: format!("{} instruction requires no operands", inst.opcode),
            span: inst.span.clone(),
            custom_label: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{
            inst_param::{Number, Register},
            instruction::Instruction,
            opcode::Opcode,
        },
        either::Either,
    };

    #[test]
    fn test_validate_load_immediate_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Lddw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        assert!(validate_load_immediate(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_load_immediate_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Lddw,
            dst: None,
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_load_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Lddw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_immediate_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::Lddw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_load_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Lddw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_immediate_has_src() {
        let inst = Instruction {
            opcode: Opcode::Lddw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_load_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Lddw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_immediate_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Lddw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_load_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Lddw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_memory_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Ldxw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        assert!(validate_load_memory(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_load_memory_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Ldxw,
            dst: None,
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        let result = validate_load_memory(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::Ldxw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_memory_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Ldxw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_load_memory(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::Ldxw
                )
            );
        }
    }

    #[test]
    fn test_validate_load_memory_missing_src() {
        let inst = Instruction {
            opcode: Opcode::Ldxw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        let result = validate_load_memory(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::Ldxw
                )
            );
        }
    }

    #[test]
    fn test_validate_store_immediate_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Stw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(8)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        assert!(validate_store_immediate(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_store_immediate_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::Stw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        let result = validate_store_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, offset, and immediate value",
                    Opcode::Stw
                )
            );
        }
    }

    #[test]
    fn test_validate_store_immediate_has_src() {
        let inst = Instruction {
            opcode: Opcode::Stw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_store_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, offset, and immediate value",
                    Opcode::Stw
                )
            );
        }
    }

    #[test]
    fn test_validate_store_register_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Stxw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        assert!(validate_store_register(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_store_register_missing_src() {
        let inst = Instruction {
            opcode: Opcode::Stxw,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(8)),
            imm: None,
            span: 0..8,
        };
        let result = validate_store_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::Stxw
                )
            );
        }
    }

    #[test]
    fn test_validate_store_register_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Stxw,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(8)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_store_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::Stxw
                )
            );
        }
    }

    #[test]
    fn test_validate_unary_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Neg64,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        assert!(validate_unary(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_unary_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Neg64,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_unary(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Neg64
                )
            );
        }
    }

    #[test]
    fn test_validate_unary_has_src() {
        let inst = Instruction {
            opcode: Opcode::Neg64,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_unary(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Neg64
                )
            );
        }
    }

    #[test]
    fn test_validate_unary_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Neg64,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_unary(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Neg64
                )
            );
        }
    }

    #[test]
    fn test_validate_unary_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Neg64,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_unary(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Neg64
                )
            );
        }
    }

    #[test]
    fn test_validate_endian_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Le,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(32))),
            span: 0..8,
        };
        assert!(validate_endian(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_endian_invalid_width() {
        let inst = Instruction {
            opcode: Opcode::Be,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(8))),
            span: 0..8,
        };
        let result = validate_endian(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires immediate value of 16, 32, or 64",
                    Opcode::Be
                )
            );
        }
    }

    #[test]
    fn test_validate_endian_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::Le,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_endian(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Le
                )
            );
        }
    }

    #[test]
    fn test_validate_endian_has_src() {
        let inst = Instruction {
            opcode: Opcode::Le,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: Some(Either::Right(Number::Int(16))),
            span: 0..8,
        };
        let result = validate_endian(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Le
                )
            );
        }
    }

    #[test]
    fn test_validate_endian_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Be,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(64))),
            span: 0..8,
        };
        let result = validate_endian(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Be
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_immediate_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Add64Imm,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        assert!(validate_binary_immediate(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_binary_immediate_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Add64Imm,
            dst: None,
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_binary_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Add64Imm
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_immediate_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::Add64Imm,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_binary_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Add64Imm
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_immediate_has_src() {
        let inst = Instruction {
            opcode: Opcode::Add64Imm,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_binary_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Add64Imm
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_immediate_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Add64Imm,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(16))),
            span: 0..8,
        };
        let result = validate_binary_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and immediate value",
                    Opcode::Add64Imm
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_register_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Add64Reg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        assert!(validate_binary_register(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_binary_rejects_signed_div_or_mod() {
        let signed = |opcode, src, imm| Instruction {
            opcode,
            dst: Some(Register { n: 0 }),
            src,
            off: Some(Either::Right(crate::opcode::SIGNED_DIV_OFF)),
            imm,
            span: 0..8,
        };
        let results = [
            validate_binary_register(&signed(Opcode::Div64Reg, Some(Register { n: 1 }), None)),
            validate_binary_register(&signed(Opcode::Mod32Reg, Some(Register { n: 1 }), None)),
            validate_binary_immediate(&signed(
                Opcode::Div64Imm,
                None,
                Some(Either::Right(Number::Int(7))),
            )),
        ];
        for result in results {
            let Err(SBPFError::BytecodeError { custom_label, .. }) = result else {
                panic!("signed div/mod must not validate: {result:?}");
            };
            assert_eq!(custom_label.as_deref(), Some("Unexpanded signed division"));
        }
    }

    #[test]
    fn test_validate_binary_register_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Add64Reg,
            dst: None,
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_binary_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and source register",
                    Opcode::Add64Reg
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_register_missing_src() {
        let inst = Instruction {
            opcode: Opcode::Add64Reg,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_binary_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and source register",
                    Opcode::Add64Reg
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_register_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Add64Reg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_binary_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and source register",
                    Opcode::Add64Reg
                )
            );
        }
    }

    #[test]
    fn test_validate_binary_register_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Add64Reg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_binary_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register and source register",
                    Opcode::Add64Reg
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Ja,
            dst: None,
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        assert!(validate_jump(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_jump_valid_has_dst() {
        let inst = Instruction {
            opcode: Opcode::Ja,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_jump(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires offset only", Opcode::Ja)
            );
        }
    }

    #[test]
    fn test_validate_jump_has_src() {
        let inst = Instruction {
            opcode: Opcode::Ja,
            dst: None,
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_jump(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires offset only", Opcode::Ja)
            );
        }
    }

    #[test]
    fn test_validate_jump_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Ja,
            dst: None,
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_jump(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires offset only", Opcode::Ja)
            );
        }
    }

    #[test]
    fn test_validate_jump_immediate_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::JeqImm,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        assert!(validate_jump_immediate(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_jump_immediate_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::JeqImm,
            dst: None,
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_jump_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, offset and immediate value",
                    Opcode::JeqImm
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_immediate_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::JeqImm,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_jump_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, offset and immediate value",
                    Opcode::JeqImm
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_register_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::JeqReg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        assert!(validate_jump_register(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_jump_register_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::JeqReg,
            dst: None,
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_jump_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::JeqReg
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_register_missing_src() {
        let inst = Instruction {
            opcode: Opcode::JeqReg,
            dst: Some(Register { n: 0 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_jump_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::JeqReg
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_register_missing_offset() {
        let inst = Instruction {
            opcode: Opcode::JeqReg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_jump_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::JeqReg
                )
            );
        }
    }

    #[test]
    fn test_validate_jump_register_has_imm() {
        let inst = Instruction {
            opcode: Opcode::JeqReg,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(42))),
            span: 0..8,
        };
        let result = validate_jump_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register, source register, and offset",
                    Opcode::JeqReg
                )
            );
        }
    }

    #[test]
    fn test_validate_call_immediate_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Call,
            dst: None,
            src: Some(Register { n: 1 }),
            off: None,
            imm: Some(Either::Right(Number::Int(100))),
            span: 0..8,
        };
        assert!(validate_call_immediate(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_call_immediate_missing_imm() {
        let inst = Instruction {
            opcode: Opcode::Call,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_call_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires source register and immediate value",
                    Opcode::Call
                )
            );
        }
    }

    #[test]
    fn test_validate_call_immediate_has_dst() {
        let inst = Instruction {
            opcode: Opcode::Call,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(100))),
            span: 0..8,
        };
        let result = validate_call_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires source register and immediate value",
                    Opcode::Call
                )
            );
        }
    }

    #[test]
    fn test_validate_call_immediate_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Call,
            dst: None,
            src: None,
            off: Some(Either::Right(10)),
            imm: Some(Either::Right(Number::Int(100))),
            span: 0..8,
        };
        let result = validate_call_immediate(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires source register and immediate value",
                    Opcode::Call
                )
            );
        }
    }

    #[test]
    fn test_validate_call_register_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Callx,
            dst: Some(Register { n: 1 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        assert!(validate_call_register(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_call_register_missing_dst() {
        let inst = Instruction {
            opcode: Opcode::Callx,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_call_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Callx
                )
            );
        }
    }

    #[test]
    fn test_validate_call_register_has_src() {
        let inst = Instruction {
            opcode: Opcode::Callx,
            dst: Some(Register { n: 0 }),
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_call_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Callx
                )
            );
        }
    }

    #[test]
    fn test_validate_call_register_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Callx,
            dst: Some(Register { n: 1 }),
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_call_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Callx
                )
            );
        }
    }

    #[test]
    fn test_validate_call_register_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Callx,
            dst: Some(Register { n: 1 }),
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(100))),
            span: 0..8,
        };
        let result = validate_call_register(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!(
                    "{} instruction requires destination register only",
                    Opcode::Callx
                )
            );
        }
    }

    #[test]
    fn test_validate_exit_valid() {
        let valid_inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        assert!(validate_exit(&valid_inst).is_ok());
    }

    #[test]
    fn test_validate_exit_has_dst() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: Some(Register { n: 0 }),
            src: None,
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_exit(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires no operands", Opcode::Exit)
            );
        }
    }

    #[test]
    fn test_validate_exit_has_src() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: Some(Register { n: 1 }),
            off: None,
            imm: None,
            span: 0..8,
        };
        let result = validate_exit(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires no operands", Opcode::Exit)
            );
        }
    }

    #[test]
    fn test_validate_exit_has_offset() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: Some(Either::Right(10)),
            imm: None,
            span: 0..8,
        };
        let result = validate_exit(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires no operands", Opcode::Exit)
            );
        }
    }

    #[test]
    fn test_validate_exit_has_imm() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: None,
            imm: Some(Either::Right(Number::Int(0))),
            span: 0..8,
        };
        let result = validate_exit(&inst);
        assert!(result.is_err());
        if let Err(SBPFError::BytecodeError { error, .. }) = result {
            assert_eq!(
                error,
                format!("{} instruction requires no operands", Opcode::Exit)
            );
        }
    }
}
