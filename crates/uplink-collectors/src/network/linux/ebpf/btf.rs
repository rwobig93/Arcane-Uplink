//! Minimal BTF reader resolving kernel struct member offsets from
//! `/sys/kernel/btf/vmlinux`. This is the loader half of the CO-RE
//! substitute described in `crates/uplink-ebpf/src/main.rs`: offsets are
//! computed against the *running* kernel and injected into the program's
//! `OFFSETS` global before load.

use super::maps::Offsets;

const MAGIC: u16 = 0xEB9F;
const KIND_INT: u32 = 1;
const KIND_PTR: u32 = 2;
const KIND_ARRAY: u32 = 3;
const KIND_STRUCT: u32 = 4;
const KIND_UNION: u32 = 5;
const KIND_ENUM: u32 = 6;
const KIND_FWD: u32 = 7;
const KIND_TYPEDEF: u32 = 8;
const KIND_VOLATILE: u32 = 9;
const KIND_CONST: u32 = 10;
const KIND_RESTRICT: u32 = 11;
const KIND_FUNC: u32 = 12;
const KIND_FUNC_PROTO: u32 = 13;
const KIND_VAR: u32 = 14;
const KIND_DATASEC: u32 = 15;
const KIND_FLOAT: u32 = 16;
const KIND_DECL_TAG: u32 = 17;
const KIND_TYPE_TAG: u32 = 18;
const KIND_ENUM64: u32 = 19;

#[derive(Debug, Clone, Copy)]
struct TypeHeader {
    name_off: u32,
    kind: u32,
    vlen: usize,
    kind_flag: bool,
    size_or_type: u32,
    /// Offset of the variable-length data in the type section.
    extra: usize,
}

#[derive(Debug, Clone)]
pub struct Btf {
    data: Vec<u8>,
    type_start: usize,
    str_start: usize,
    str_len: usize,
    /// Index `i` holds type id `i + 1`.
    types: Vec<TypeHeader>,
}

impl Btf {
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        let u32_at = |d: &[u8], at: usize| -> Result<u32, String> {
            d.get(at..at + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| format!("BTF truncated at {at}"))
        };
        if data.len() < 24 || u16::from_le_bytes([data[0], data[1]]) != MAGIC {
            return Err("not little-endian BTF (bad magic)".into());
        }
        let hdr_len = u32_at(&data, 4)? as usize;
        let type_start = hdr_len + u32_at(&data, 8)? as usize;
        let type_len = u32_at(&data, 12)? as usize;
        let str_start = hdr_len + u32_at(&data, 16)? as usize;
        let str_len = u32_at(&data, 20)? as usize;
        if type_start + type_len > data.len() || str_start + str_len > data.len() {
            return Err("BTF sections exceed data".into());
        }
        let mut types = Vec::new();
        let mut pos = type_start;
        let end = type_start + type_len;
        while pos < end {
            let name_off = u32_at(&data, pos)?;
            let info = u32_at(&data, pos + 4)?;
            let size_or_type = u32_at(&data, pos + 8)?;
            let kind = (info >> 24) & 0x1F;
            let vlen = (info & 0xFFFF) as usize;
            let extra = pos + 12;
            let extra_len = match kind {
                KIND_INT | KIND_VAR | KIND_DECL_TAG => 4,
                KIND_ARRAY => 12,
                KIND_STRUCT | KIND_UNION | KIND_DATASEC | KIND_ENUM64 => 12 * vlen,
                KIND_ENUM | KIND_FUNC_PROTO => 8 * vlen,
                KIND_PTR | KIND_FWD | KIND_TYPEDEF | KIND_VOLATILE | KIND_CONST | KIND_RESTRICT
                | KIND_FUNC | KIND_FLOAT | KIND_TYPE_TAG => 0,
                other => return Err(format!("unknown BTF kind {other} at {pos}")),
            };
            types.push(TypeHeader {
                name_off,
                kind,
                vlen,
                kind_flag: info >> 31 == 1,
                size_or_type,
                extra,
            });
            pos = extra + extra_len;
        }
        Ok(Self {
            data,
            type_start,
            str_start,
            str_len,
            types,
        })
    }

    pub fn from_sys_fs() -> Result<Self, String> {
        let data = std::fs::read(crate::network::linux::probe::BTF_PATH)
            .map_err(|e| format!("reading kernel BTF: {e}"))?;
        Self::parse(data)
    }

    fn name(&self, off: u32) -> &str {
        let start = self.str_start + off as usize;
        let end = self.str_start + self.str_len;
        let bytes = self.data.get(start..end).unwrap_or_default();
        let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..len]).unwrap_or_default()
    }

    fn ty(&self, id: u32) -> Option<&TypeHeader> {
        self.types.get((id as usize).checked_sub(1)?)
    }

    fn u32_at(&self, at: usize) -> u32 {
        let b = &self.data[at..at + 4];
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn strip_modifiers(&self, mut id: u32) -> Option<u32> {
        for _ in 0..32 {
            let t = self.ty(id)?;
            match t.kind {
                KIND_TYPEDEF | KIND_VOLATILE | KIND_CONST | KIND_RESTRICT | KIND_TYPE_TAG => {
                    id = t.size_or_type
                }
                _ => return Some(id),
            }
        }
        None
    }

    /// Type id of the first complete struct named `name`.
    pub fn struct_id(&self, name: &str) -> Option<u32> {
        self.types
            .iter()
            .position(|t| t.kind == KIND_STRUCT && t.vlen > 0 && self.name(t.name_off) == name)
            .map(|i| i as u32 + 1)
    }

    /// Byte offset of `member` in struct `name`, descending into anonymous
    /// struct/union members. `None` if absent or a bitfield.
    pub fn member_offset(&self, name: &str, member: &str) -> Option<u32> {
        let bits = self.member_bits(self.struct_id(name)?, member, 0)?;
        (bits % 8 == 0).then_some((bits / 8) as u32)
    }

    fn member_bits(&self, id: u32, member: &str, depth: usize) -> Option<u64> {
        let t = self.ty(id)?;
        if !(t.kind == KIND_STRUCT || t.kind == KIND_UNION) || depth > 8 {
            return None;
        }
        for i in 0..t.vlen {
            let at = t.extra + i * 12;
            let name_off = self.u32_at(at);
            let member_type = self.u32_at(at + 4);
            let raw = self.u32_at(at + 8);
            let bit_off = u64::from(if t.kind_flag { raw & 0x00FF_FFFF } else { raw });
            let member_name = self.name(name_off);
            if member_name == member {
                return Some(bit_off);
            }
            if member_name.is_empty() {
                if let Some(inner) = self
                    .strip_modifiers(member_type)
                    .and_then(|inner_id| self.member_bits(inner_id, member, depth + 1))
                {
                    return Some(bit_off + inner);
                }
            }
        }
        None
    }

    /// Number of types parsed (diagnostics).
    pub fn type_count(&self) -> usize {
        self.types.len()
    }

    #[doc(hidden)]
    pub fn type_section_start(&self) -> usize {
        self.type_start
    }
}

/// Resolves every offset the eBPF programs need.
pub fn resolve_offsets(btf: &Btf) -> Result<Offsets, String> {
    let need = |s: &str, m: &str| {
        btf.member_offset(s, m)
            .ok_or_else(|| format!("BTF has no usable {s}.{m}"))
    };
    let v6_daddr = btf.member_offset("sock_common", "skc_v6_daddr");
    let v6_saddr = btf.member_offset("sock_common", "skc_v6_rcv_saddr");
    Ok(Offsets {
        valid: 1,
        has_ipv6: u32::from(v6_daddr.is_some() && v6_saddr.is_some()),
        skc_daddr: need("sock_common", "skc_daddr")?,
        skc_rcv_saddr: need("sock_common", "skc_rcv_saddr")?,
        skc_dport: need("sock_common", "skc_dport")?,
        skc_num: need("sock_common", "skc_num")?,
        skc_family: need("sock_common", "skc_family")?,
        skc_v6_daddr: v6_daddr.unwrap_or(0),
        skc_v6_rcv_saddr: v6_saddr.unwrap_or(0),
        msghdr_msg_name: need("msghdr", "msg_name")?,
        skb_head: need("sk_buff", "head")?,
        skb_network_header: need("sk_buff", "network_header")?,
        skb_transport_header: need("sk_buff", "transport_header")?,
    })
}
