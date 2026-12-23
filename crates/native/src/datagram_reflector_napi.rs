//! The datagram reflector's rule as JavaScript writes it.

use crate::datagram_reflector::{
    CompiledRule, ReflectorMatch, ReflectorOp, ReflectorRule, RuleError, compile,
};
use napi_derive::napi;

#[napi(object)]
pub struct ReflectorMatchInput {
    pub offset: u32,
    pub bytes: Vec<u8>,
}

/// One rewrite. `op` selects which of the optional fields are read:
/// `copy` uses `from`, `to`, `length`; `nowNs` and `holdNs` use `at`;
/// `zero` uses `at`, `length`; `set` uses `at`, `value`.
#[napi(object)]
pub struct ReflectorOpInput {
    pub op: String,
    pub at: Option<u32>,
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub length: Option<u32>,
    pub value: Option<u32>,
}

#[napi(object)]
pub struct DatagramReflectorRuleInput {
    pub min_length: u32,
    pub reply_length: u32,
    pub matches: Vec<ReflectorMatchInput>,
    pub rewrite: Vec<ReflectorOpInput>,
}

fn required(field: Option<u32>, op: &str, name: &str) -> Result<u32, RuleError> {
    field.ok_or_else(|| RuleError::Shape(format!("op {op} requires {name}")))
}

fn rewrite(op: &ReflectorOpInput) -> Result<ReflectorOp, RuleError> {
    Ok(match op.op.as_str() {
        "copy" => ReflectorOp::Copy {
            length: required(op.length, "copy", "length")?,
            from: required(op.from, "copy", "from")?,
            to: required(op.to, "copy", "to")?,
        },
        "nowNs" => ReflectorOp::NowNs {
            at: required(op.at, "nowNs", "at")?,
        },
        "holdNs" => ReflectorOp::HoldNs {
            at: required(op.at, "holdNs", "at")?,
        },
        "zero" => ReflectorOp::Zero {
            at: required(op.at, "zero", "at")?,
            length: required(op.length, "zero", "length")?,
        },
        "set" => ReflectorOp::Set {
            value: required(op.value, "set", "value")?,
            at: required(op.at, "set", "at")?,
        },
        other => return Err(RuleError::Shape(format!("unknown op {other}"))),
    })
}

pub(crate) fn compile_input(input: DatagramReflectorRuleInput) -> Result<CompiledRule, RuleError> {
    compile(&ReflectorRule {
        min_length: input.min_length,
        reply_length: input.reply_length,
        matches: input
            .matches
            .into_iter()
            .map(|m| ReflectorMatch {
                offset: m.offset,
                bytes: m.bytes,
            })
            .collect(),
        rewrite: input
            .rewrite
            .iter()
            .map(rewrite)
            .collect::<Result<_, _>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(name: &str) -> ReflectorOpInput {
        ReflectorOpInput {
            op: name.to_string(),
            at: None,
            from: None,
            to: None,
            length: None,
            value: None,
        }
    }

    fn refusal(op: ReflectorOpInput) -> String {
        let input = DatagramReflectorRuleInput {
            min_length: 8,
            reply_length: 8,
            matches: vec![ReflectorMatchInput {
                offset: 0,
                bytes: vec![1],
            }],
            rewrite: vec![op],
        };
        match compile_input(input) {
            Err(RuleError::Shape(message)) => message,
            other => panic!("expected a shape refusal, got {other:?}"),
        }
    }

    #[test]
    fn an_op_that_is_unknown_or_incomplete_is_a_shape_error() {
        assert_eq!(refusal(op("xor")), "unknown op xor");
        for (name, field) in [
            ("copy", "length"),
            ("nowNs", "at"),
            ("holdNs", "at"),
            ("zero", "at"),
            ("set", "value"),
        ] {
            assert_eq!(refusal(op(name)), format!("op {name} requires {field}"));
        }
    }

    #[test]
    fn each_op_reads_its_own_fields() {
        let full = |name: &str| ReflectorOpInput {
            at: Some(1),
            from: Some(2),
            to: Some(3),
            length: Some(4),
            value: Some(5),
            ..op(name)
        };
        let read = |name: &str| format!("{:?}", rewrite(&full(name)).expect("complete"));
        assert_eq!(read("copy"), "Copy { from: 2, to: 3, length: 4 }");
        assert_eq!(read("nowNs"), "NowNs { at: 1 }");
        assert_eq!(read("holdNs"), "HoldNs { at: 1 }");
        assert_eq!(read("zero"), "Zero { at: 1, length: 4 }");
        assert_eq!(read("set"), "Set { at: 1, value: 5 }");
    }
}
