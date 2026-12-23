//! The datagram reflector: replies a server sends without the application.

use crate::fault::{Fault, WT_E_INTERNAL, explained, wt_error};
use crate::raw::{self, Out, export};
use crate::server::{get as server_of, wt_server};
use std::sync::Arc;
use webtransport_core::datagram_reflector::{
    ReflectorMatch, ReflectorOp, ReflectorRule, compile, set_rule,
};

/// Copies `length` bytes from `from` in the datagram to `at` in the reply.
pub const WT_REFLECT_COPY: u32 = 0;
/// The time, 8 bytes with the low one first, in nanoseconds.
pub const WT_REFLECT_NOW: u32 = 1;
/// How long the datagram was held, written like the time.
pub const WT_REFLECT_HELD: u32 = 2;
/// `length` zeros.
pub const WT_REFLECT_ZERO: u32 = 3;
/// The byte `value`.
pub const WT_REFLECT_SET: u32 = 4;

/// Bytes a datagram must have at `offset`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_reflect_match {
    pub offset: u32,
    pub reserved: u32,
    pub data: *const u8,
    pub data_len: usize,
}

/// One change of the reply. A field its kind does not name is ignored.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_reflect_edit {
    /// A `WT_REFLECT_` value.
    pub kind: u32,
    pub at: u32,
    pub from: u32,
    pub length: u32,
    pub value: u32,
}

/// Which datagrams are answered, and how: the reply is the first
/// `reply_length` bytes of the datagram with the edits made in order.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct wt_experimental_reflect_rule {
    pub struct_size: u32,
    pub min_length: u32,
    pub reply_length: u32,
    pub reserved: u32,
    pub matches: *const wt_experimental_reflect_match,
    pub match_count: usize,
    pub edits: *const wt_experimental_reflect_edit,
    pub edit_count: usize,
}

impl wt_experimental_reflect_edit {
    fn to_core(self) -> Result<ReflectorOp, Fault> {
        let Self {
            at, from, length, ..
        } = self;
        Ok(match self.kind {
            WT_REFLECT_COPY => ReflectorOp::Copy {
                from,
                to: at,
                length,
            },
            WT_REFLECT_NOW => ReflectorOp::NowNs { at },
            WT_REFLECT_HELD => ReflectorOp::HoldNs { at },
            WT_REFLECT_ZERO => ReflectorOp::Zero { at, length },
            WT_REFLECT_SET => ReflectorOp::Set {
                at,
                value: self.value,
            },
            _ => return Err(Fault::invalid("kind is not a WT_REFLECT_ value")),
        })
    }
}

impl wt_experimental_reflect_rule {
    /// # Safety
    /// `from` is what the header says it is.
    unsafe fn read(from: *const Self) -> Result<ReflectorRule, Fault> {
        let nothing = Self {
            struct_size: 0,
            min_length: 0,
            reply_length: 0,
            reserved: 0,
            matches: std::ptr::null(),
            match_count: 0,
            edits: std::ptr::null(),
            edit_count: 0,
        };
        // SAFETY: the same contract, and the struct starts with its size.
        let own = unsafe { raw::config(from, nothing) }?;
        // SAFETY: the same contract.
        let given = unsafe { raw::array(own.matches, own.match_count) }?;
        let mut matches = Vec::with_capacity(given.len());
        for one in given {
            // SAFETY: the same contract.
            let bytes = unsafe { raw::bytes(one.data, one.data_len) }?.to_vec();
            matches.push(ReflectorMatch {
                offset: one.offset,
                bytes,
            });
        }
        // SAFETY: the same contract.
        let edits = unsafe { raw::array(own.edits, own.edit_count) }?;
        Ok(ReflectorRule {
            min_length: own.min_length,
            reply_length: own.reply_length,
            matches,
            rewrite: edits
                .iter()
                .map(|edit| edit.to_core())
                .collect::<Result<_, _>>()?,
        })
    }
}

export! {
    /// Answers datagrams by this rule in place of the one before it; null
    /// ends that. A datagram it answers is not given to the application.
    fn wt_experimental_server_set_reflector(server: wt_server, rule: *const wt_experimental_reflect_rule, error: Out<'_, wt_error>) {
        explained(error, || {
            let server = server_of(server)?;
            let rule = if rule.is_null() {
                None
            } else {
                // SAFETY: the header's contract for `rule`.
                let rule = unsafe { wt_experimental_reflect_rule::read(rule) }?;
                Some(Arc::new(compile(&rule).map_err(|e| Fault::invalid(e.message()))?))
            };
            set_rule(server.core.id, rule).map_err(|e| Fault::new(WT_E_INTERNAL, e.to_string()))
        })
    }
}
