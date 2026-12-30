//! Transaction and message decoding for Solana Legacy, V0 and V1 transactions.

use crate::aggregator::{decode_jupiter_rfq_fill, JUPITER_PROGRAM_ID};
use crate::analysis::analyze_fill;
use crate::decode::{
    decode_fill_instruction, is_fill_exact_in, read_u8, FILL_ACCOUNT_LABELS,
    FILL_EXACT_IN_ACCOUNT_COUNT, RFQ_V2_PROGRAM_ID,
};
use crate::error::FillDecoderError;
use crate::types::{FillAnalysis, FillExactInInstruction, FillMints, Side};

/// Solana sysvar pubkey: `Sysvar1nstructions1111111111111111111111111`.
const INSTRUCTIONS_SYSVAR_PUBKEY: &str = "Sysvar1nstructions1111111111111111111111111";

/// First byte of a version 1 transaction (SIMD-0385).
const V1_PREFIX: u8 = 0x81;
const V1_MAX_SIZE: usize = 4096;

/// Solana message version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageVersion {
    Legacy,
    V0,
    V1,
}

impl std::fmt::Display for MessageVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Legacy => write!(f, "Legacy"),
            Self::V0 => write!(f, "V0"),
            Self::V1 => write!(f, "V1"),
        }
    }
}

/// Solana message header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageHeader {
    pub num_required_signatures: u8,
    pub num_readonly_signed_accounts: u8,
    pub num_readonly_unsigned_accounts: u8,
}

/// An account resolved from the transaction's account-key list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAccount {
    /// Index in the message's full account list.
    pub index: u8,
    /// Base-58 public key, or `"LookupWritable[N]"` / `"LookupReadonly[N]"`
    /// for addresses that live in an on-chain lookup table.
    pub pubkey: String,
    /// Whether this account signed the transaction.
    pub is_signer: bool,
    /// Whether this account is writable.
    pub is_writable: bool,
    /// Human-readable label (only set for `fill_exact_in` accounts).
    pub label: Option<String>,
}

/// A decoded compiled instruction.
#[derive(Debug, Clone)]
pub struct DecodedInstruction {
    /// Position of this instruction in the message.
    pub instruction_index: usize,
    /// Index of the program account in the message key list.
    pub program_id_index: u8,
    /// Base-58 program ID.
    pub program_id: String,
    /// Raw account indices from the compiled instruction.
    pub account_indices: Vec<u8>,
    /// Resolved accounts with signer/writable/label metadata.
    pub accounts: Vec<ResolvedAccount>,
    /// Raw instruction data.
    pub data: Vec<u8>,
    /// Decoded fill + sweep analysis (present only for `fill_exact_in`).
    pub fill: Option<(FillExactInInstruction, FillAnalysis)>,
    /// Mints involved in the fill, populated once the fill block is identified
    /// (may contain lookup placeholders until resolved).
    pub fill_mints: Option<FillMints>,
}

/// An address-table lookup entry (V0 messages only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressTableLookup {
    /// Base-58 lookup-table address.
    pub account_key: String,
    /// Indices into the table for writable accounts.
    pub writable_indexes: Vec<u8>,
    /// Indices into the table for read-only accounts.
    pub readonly_indexes: Vec<u8>,
}

/// A fully decoded Solana message.
#[derive(Debug, Clone)]
pub struct DecodedMessage {
    pub version: MessageVersion,
    pub header: MessageHeader,
    /// Base-58 static account keys.
    pub account_keys: Vec<String>,
    /// Base-58 recent blockhash.
    pub recent_blockhash: String,
    /// All instructions in order.
    pub instructions: Vec<DecodedInstruction>,
    /// V0 address-table lookups (empty for Legacy and V1).
    pub address_table_lookups: Vec<AddressTableLookup>,
}

/// A fully decoded Solana transaction (signatures + message).
#[derive(Debug, Clone)]
pub struct DecodedTransaction {
    /// Base-58 signatures.
    pub signatures: Vec<String>,
    /// The decoded message.
    pub message: DecodedMessage,
}

/// Find the start position of the 11-account `fill_exact_in` block within a
/// Jupiter route instruction's account list.
///
/// Anchored on the RFQ v2 program ID (which Jupiter's CPI dispatch passes as
/// the entry preceding each step's accounts), then validated against the
/// expected `fill_exact_in` signature shape:
///   - position 1 (`fill_authority`) must be a signer,
///   - position 10 (`instructions_sysvar`) must be the sysvar pubkey **OR** a
///     lookup-table placeholder (since the sysvar may live in an ALT).
fn find_embedded_fill_block(accounts: &[ResolvedAccount]) -> Option<usize> {
    for (pos, acct) in accounts.iter().enumerate() {
        if acct.pubkey != RFQ_V2_PROGRAM_ID {
            continue;
        }
        let block_start = pos + 1;
        let Some(block) = accounts.get(block_start..block_start + FILL_EXACT_IN_ACCOUNT_COUNT)
        else {
            continue;
        };
        if !block[1].is_signer {
            continue;
        }
        let sysvar = &block[10];
        let is_sysvar_or_lookup = sysvar.pubkey == INSTRUCTIONS_SYSVAR_PUBKEY
            || sysvar.pubkey.starts_with("LookupReadonly[");
        if !is_sysvar_or_lookup {
            continue;
        }
        return Some(block_start);
    }
    None
}

/// Read base_mint / quote_mint from a labeled fill account block (positions 6
/// and 7 in the standard `fill_exact_in` layout) and combine with the taker's
/// side to produce a full `FillMints`.
fn resolve_fill_mints_from_block(
    accounts: &[ResolvedAccount],
    block_start: usize,
    taker_side: Side,
) -> Option<FillMints> {
    let base_mint = accounts.get(block_start + 6)?.pubkey.clone();
    let quote_mint = accounts.get(block_start + 7)?.pubkey.clone();
    Some(FillMints::from_base_quote(
        base_mint, quote_mint, taker_side,
    ))
}

/// Populate `fill`, `fill_mints`, and fill account labels from an instruction's
/// `program_id`, `data`, and current `accounts`.
///
/// Called during initial message parsing and again after `resolve_address_lookups`
/// replaces ALT placeholders with real pubkeys, so an embedded fill whose
/// `RFQ_V2_PROGRAM_ID` lives in a lookup table is decoded once that table is
/// resolved (and a second RFQ program or non-sysvar account revealed by a table
/// is rejected).
pub(crate) fn populate_fill(ix: &mut DecodedInstruction) {
    for acct in &mut ix.accounts {
        acct.label = None;
    }

    let is_rfq_program = ix.program_id == RFQ_V2_PROGRAM_ID;
    let is_jupiter_program = ix.program_id == JUPITER_PROGRAM_ID;
    let is_direct_fill = is_rfq_program && is_fill_exact_in(&ix.data);

    // A fill is only trusted from the program that executes it: a direct
    // fill_exact_in from the RFQ program, an embedded one from Jupiter.
    let candidate = if is_direct_fill {
        decode_fill_instruction(&ix.data)
            .ok()
            .and_then(|fill_ix| analyze_fill(&fill_ix).ok().map(|a| (fill_ix, a)))
    } else if is_jupiter_program {
        decode_jupiter_rfq_fill(&ix.data)
    } else {
        None
    };

    // An embedded fill needs exactly one RFQ program account and its
    // 11-account block; otherwise the route is ambiguous or a decoy.
    let embedded_block_start = if candidate.is_some() && !is_direct_fill {
        let rfq_program_count = ix
            .accounts
            .iter()
            .filter(|acct| acct.pubkey == RFQ_V2_PROGRAM_ID)
            .count();
        if rfq_program_count == 1 {
            find_embedded_fill_block(&ix.accounts)
        } else {
            None
        }
    } else {
        None
    };

    ix.fill = if is_direct_fill || embedded_block_start.is_some() {
        candidate
    } else {
        None
    };

    let block_start = if is_direct_fill {
        Some(0)
    } else {
        embedded_block_start
    };

    ix.fill_mints = match (&ix.fill, block_start) {
        (Some((fill_ix, _)), Some(start)) => {
            resolve_fill_mints_from_block(&ix.accounts, start, fill_ix.taker_side)
        }
        _ => None,
    };

    if let Some(start) = block_start {
        for (offset, label) in FILL_ACCOUNT_LABELS.iter().enumerate() {
            if let Some(acct) = ix.accounts.get_mut(start + offset) {
                acct.label = Some((*label).to_string());
            }
        }
    }
}

/// Read Solana's compact-u16 variable-length encoding.
fn read_compact_u16(data: &[u8], offset: &mut usize) -> crate::Result<u16> {
    let mut val: u16 = 0;
    for i in 0..3u32 {
        if *offset >= data.len() {
            return Err(FillDecoderError::other(
                "unexpected end of data reading compact-u16",
            ));
        }
        let byte = data[*offset];
        *offset += 1;
        val |= ((byte & 0x7f) as u16) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok(val);
        }
    }
    Err(FillDecoderError::other("compact-u16 exceeded 3 bytes"))
}

/// Read exactly `N` bytes into a fixed-size array.
fn read_bytes_fixed<const N: usize>(data: &[u8], offset: &mut usize) -> crate::Result<[u8; N]> {
    if *offset + N > data.len() {
        return Err(FillDecoderError::other(format!(
            "unexpected end of data: need {} bytes at offset {}, have {}",
            N,
            *offset,
            data.len()
        )));
    }
    let mut buf = [0u8; N];
    buf.copy_from_slice(&data[*offset..*offset + N]);
    *offset += N;
    Ok(buf)
}

/// Read `len` bytes into a `Vec`.
fn read_bytes_vec(data: &[u8], offset: &mut usize, len: usize) -> crate::Result<Vec<u8>> {
    if *offset + len > data.len() {
        return Err(FillDecoderError::other(format!(
            "unexpected end of data: need {} bytes at offset {}, have {}",
            len,
            *offset,
            data.len()
        )));
    }
    let bytes = data[*offset..*offset + len].to_vec();
    *offset += len;
    Ok(bytes)
}

/// Simple hex encoder (avoids adding a hex crate).
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Decode a base-64 encoded Solana transaction (signatures + message).
pub fn decode_transaction_base64(input: &str) -> crate::Result<DecodedTransaction> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let bytes = STANDARD
        .decode(input)
        .map_err(|e| FillDecoderError::other(format!("invalid base64: {e}")))?;
    decode_transaction_bytes(&bytes)
}

/// Decode a Solana transaction from raw bytes (signatures + message).
pub fn decode_transaction_bytes(data: &[u8]) -> crate::Result<DecodedTransaction> {
    let mut offset = 0;

    // From version 1 on, a transaction starts with its version and ends with its signatures. The
    // formats before it start with the number of signatures.
    let (signatures, message) = match data.first() {
        Some(&V1_PREFIX) => {
            let message = parse_v1_message(data, &mut offset)?;
            let num_sigs = message.header.num_required_signatures as usize;
            (read_signatures(data, &mut offset, num_sigs)?, message)
        }
        Some(0x80..) => return Err(FillDecoderError::other("unsupported transaction version")),
        _ => {
            let num_sigs = read_compact_u16(data, &mut offset)? as usize;
            let signatures = read_signatures(data, &mut offset, num_sigs)?;
            (signatures, parse_message(data, &mut offset)?)
        }
    };

    Ok(DecodedTransaction {
        signatures,
        message,
    })
}

fn read_signatures(data: &[u8], offset: &mut usize, count: usize) -> crate::Result<Vec<String>> {
    (0..count)
        .map(|_| Ok(bs58::encode(read_bytes_fixed::<64>(data, offset)?).into_string()))
        .collect()
}

/// Raw intermediate instruction before account resolution.
struct RawInstruction {
    program_id_index: u8,
    account_indices: Vec<u8>,
    data: Vec<u8>,
}

/// Raw intermediate address-table lookup.
struct RawLookup {
    account_key: [u8; 32],
    writable_indexes: Vec<u8>,
    readonly_indexes: Vec<u8>,
}

fn parse_message(data: &[u8], offset: &mut usize) -> crate::Result<DecodedMessage> {
    if *offset >= data.len() {
        return Err(FillDecoderError::other("empty message data"));
    }

    // Version prefix
    let version = match data[*offset] {
        0x80 => {
            *offset += 1;
            MessageVersion::V0
        }
        0x81.. => return Err(FillDecoderError::other("unsupported message version")),
        _ => MessageVersion::Legacy,
    };

    let header = read_header(data, offset)?;

    // Static account keys
    let num_static = read_compact_u16(data, offset)? as usize;
    let mut static_keys: Vec<[u8; 32]> = Vec::with_capacity(num_static);
    for _ in 0..num_static {
        static_keys.push(read_bytes_fixed(data, offset)?);
    }

    // Recent blockhash
    let blockhash: [u8; 32] = read_bytes_fixed(data, offset)?;

    // Instructions (raw)
    let num_ixs = read_compact_u16(data, offset)? as usize;
    let mut raw_ixs: Vec<RawInstruction> = Vec::with_capacity(num_ixs);
    for _ in 0..num_ixs {
        let program_id_index = read_u8(data, offset)?;
        let num_accounts = read_compact_u16(data, offset)? as usize;
        let mut account_indices = Vec::with_capacity(num_accounts);
        for _ in 0..num_accounts {
            account_indices.push(read_u8(data, offset)?);
        }
        let data_len = read_compact_u16(data, offset)? as usize;
        let ix_data = read_bytes_vec(data, offset, data_len)?;
        raw_ixs.push(RawInstruction {
            program_id_index,
            account_indices,
            data: ix_data,
        });
    }

    // Address table lookups (V0 only)
    let mut raw_lookups: Vec<RawLookup> = Vec::new();
    if version == MessageVersion::V0 && *offset < data.len() {
        let num_lookups = read_compact_u16(data, offset)? as usize;
        for _ in 0..num_lookups {
            let account_key: [u8; 32] = read_bytes_fixed(data, offset)?;
            let nw = read_compact_u16(data, offset)? as usize;
            let mut writable_indexes = Vec::with_capacity(nw);
            for _ in 0..nw {
                writable_indexes.push(read_u8(data, offset)?);
            }
            let nr = read_compact_u16(data, offset)? as usize;
            let mut readonly_indexes = Vec::with_capacity(nr);
            for _ in 0..nr {
                readonly_indexes.push(read_u8(data, offset)?);
            }
            raw_lookups.push(RawLookup {
                account_key,
                writable_indexes,
                readonly_indexes,
            });
        }
    }

    Ok(build_message(
        version,
        header,
        &static_keys,
        blockhash,
        raw_ixs,
        raw_lookups,
    ))
}

fn read_header(data: &[u8], offset: &mut usize) -> crate::Result<MessageHeader> {
    Ok(MessageHeader {
        num_required_signatures: read_u8(data, offset)?,
        num_readonly_signed_accounts: read_u8(data, offset)?,
        num_readonly_unsigned_accounts: read_u8(data, offset)?,
    })
}

fn parse_v1_message(data: &[u8], offset: &mut usize) -> crate::Result<DecodedMessage> {
    *offset += 1; // the version
    let header = read_header(data, offset)?;
    // Code without version 1 support takes the first two bytes for the number of signatures (1 if
    // there is no signer, else at least 129, or 8 KB) and would sign a message that follows them.
    if header.num_required_signatures == 0 || data.len() > V1_MAX_SIZE {
        return Err(FillDecoderError::other(
            "version 1 transaction is too large or has no signer",
        ));
    }

    // Bits 0 and 1 are the priority fee, bits 2 to 4 are one limit each. The length of an unknown
    // value is unknown too, so nothing behind it could be read.
    let config_mask = u32::from_le_bytes(read_bytes_fixed(data, offset)?);
    if config_mask > 0b11111 || matches!(config_mask & 0b11, 0b01 | 0b10) {
        return Err(FillDecoderError::other("unknown transaction config"));
    }

    let blockhash: [u8; 32] = read_bytes_fixed(data, offset)?;
    let num_ixs = read_u8(data, offset)?;
    let num_keys = read_u8(data, offset)?;
    let keys = (0..num_keys)
        .map(|_| read_bytes_fixed(data, offset))
        .collect::<crate::Result<Vec<[u8; 32]>>>()?;
    read_bytes_vec(data, offset, 4 * config_mask.count_ones() as usize)?;

    // All instruction headers come before the accounts and data of the first instruction
    let ix_headers = (0..num_ixs)
        .map(|_| read_bytes_fixed(data, offset))
        .collect::<crate::Result<Vec<[u8; 4]>>>()?;
    let mut raw_ixs = Vec::with_capacity(ix_headers.len());
    for [program_id_index, num_accounts, len_low, len_high] in ix_headers {
        let account_indices = read_bytes_vec(data, offset, num_accounts as usize)?;
        let data_len = u16::from_le_bytes([len_low, len_high]);
        let ix_data = read_bytes_vec(data, offset, data_len as usize)?;
        // There are no lookup tables, so every index has to be one of the keys
        if program_id_index >= num_keys || account_indices.iter().any(|&index| index >= num_keys) {
            return Err(FillDecoderError::other("account index out of range"));
        }
        raw_ixs.push(RawInstruction {
            program_id_index,
            account_indices,
            data: ix_data,
        });
    }

    Ok(build_message(
        MessageVersion::V1,
        header,
        &keys,
        blockhash,
        raw_ixs,
        vec![],
    ))
}

fn build_message(
    version: MessageVersion,
    header: MessageHeader,
    static_keys: &[[u8; 32]],
    blockhash: [u8; 32],
    raw_ixs: Vec<RawInstruction>,
    raw_lookups: Vec<RawLookup>,
) -> DecodedMessage {
    let num_static = static_keys.len();
    let num_required_signatures = header.num_required_signatures;
    let num_readonly_signed = header.num_readonly_signed_accounts;
    let num_readonly_unsigned = header.num_readonly_unsigned_accounts;
    let total_writable_lookups: usize = raw_lookups.iter().map(|l| l.writable_indexes.len()).sum();
    let writable_lookup_end = num_static + total_writable_lookups;

    let account_keys: Vec<String> = static_keys
        .iter()
        .map(|k| bs58::encode(k).into_string())
        .collect();

    let recent_blockhash = bs58::encode(&blockhash).into_string();

    // Helper closure: resolve one account index
    let resolve = |idx: u8| -> ResolvedAccount {
        let i = idx as usize;
        if i < num_static {
            let is_signer = i < num_required_signatures as usize;
            let is_writable = if is_signer {
                i < (num_required_signatures.saturating_sub(num_readonly_signed)) as usize
            } else {
                i < num_static.saturating_sub(num_readonly_unsigned as usize)
            };
            ResolvedAccount {
                index: idx,
                pubkey: account_keys[i].clone(),
                is_signer,
                is_writable,
                label: None,
            }
        } else if i < writable_lookup_end {
            ResolvedAccount {
                index: idx,
                pubkey: format!("LookupWritable[{}]", i - num_static),
                is_signer: false,
                is_writable: true,
                label: None,
            }
        } else {
            ResolvedAccount {
                index: idx,
                pubkey: format!("LookupReadonly[{}]", i - writable_lookup_end),
                is_signer: false,
                is_writable: false,
                label: None,
            }
        }
    };

    // Resolve instructions
    let instructions: Vec<DecodedInstruction> = raw_ixs
        .into_iter()
        .enumerate()
        .map(|(ix_idx, raw)| {
            let program_id = if (raw.program_id_index as usize) < account_keys.len() {
                account_keys[raw.program_id_index as usize].clone()
            } else {
                format!("Unknown(index={})", raw.program_id_index)
            };

            let accounts: Vec<ResolvedAccount> = raw
                .account_indices
                .iter()
                .map(|&idx| resolve(idx))
                .collect();

            let mut ix = DecodedInstruction {
                instruction_index: ix_idx,
                program_id_index: raw.program_id_index,
                program_id,
                account_indices: raw.account_indices,
                accounts,
                data: raw.data,
                fill: None,
                fill_mints: None,
            };
            populate_fill(&mut ix);
            ix
        })
        .collect();

    let address_table_lookups: Vec<AddressTableLookup> = raw_lookups
        .into_iter()
        .map(|l| AddressTableLookup {
            account_key: bs58::encode(&l.account_key).into_string(),
            writable_indexes: l.writable_indexes,
            readonly_indexes: l.readonly_indexes,
        })
        .collect();

    DecodedMessage {
        version,
        header,
        account_keys,
        recent_blockhash,
        instructions,
        address_table_lookups,
    }
}

impl std::fmt::Display for DecodedTransaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "=== Decoded Transaction ===")?;
        writeln!(f, "Signatures ({}):", self.signatures.len())?;
        for (i, sig) in self.signatures.iter().enumerate() {
            writeln!(f, "  [{}] {}", i, sig)?;
        }
        writeln!(f)?;
        write!(f, "{}", self.message)
    }
}

impl std::fmt::Display for DecodedMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Message Version: {}", self.version)?;
        writeln!(
            f,
            "Header: {} required sigs, {} readonly signed, {} readonly unsigned",
            self.header.num_required_signatures,
            self.header.num_readonly_signed_accounts,
            self.header.num_readonly_unsigned_accounts,
        )?;
        writeln!(f)?;

        writeln!(f, "Account Keys ({}):", self.account_keys.len())?;
        for (i, key) in self.account_keys.iter().enumerate() {
            let signer = i < self.header.num_required_signatures as usize;
            let writable = if signer {
                i < (self
                    .header
                    .num_required_signatures
                    .saturating_sub(self.header.num_readonly_signed_accounts))
                    as usize
            } else {
                i < self
                    .account_keys
                    .len()
                    .saturating_sub(self.header.num_readonly_unsigned_accounts as usize)
            };
            let flags = match (signer, writable) {
                (true, true) => "SIGNER WRITABLE",
                (true, false) => "SIGNER READONLY",
                (false, true) => "WRITABLE",
                (false, false) => "READONLY",
            };
            writeln!(f, "  #{:<2} [{}] {}", i, flags, key)?;
        }
        writeln!(f)?;

        writeln!(f, "Recent Blockhash: {}", self.recent_blockhash)?;
        writeln!(f)?;

        writeln!(f, "Instructions ({}):", self.instructions.len())?;
        for ix in &self.instructions {
            write!(f, "{}", ix)?;
        }

        if !self.address_table_lookups.is_empty() {
            writeln!(f)?;
            writeln!(
                f,
                "Address Table Lookups ({}):",
                self.address_table_lookups.len()
            )?;
            for (i, lookup) in self.address_table_lookups.iter().enumerate() {
                writeln!(f, "  [{}] Table: {}", i, lookup.account_key)?;
                writeln!(f, "      Writable indices: {:?}", lookup.writable_indexes)?;
                writeln!(f, "      Readonly indices: {:?}", lookup.readonly_indexes)?;
            }
        }

        Ok(())
    }
}

impl std::fmt::Display for DecodedInstruction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let tag = if self.fill.is_some() {
            " [fill_exact_in]"
        } else {
            ""
        };
        writeln!(
            f,
            "  Instruction #{}{}: program={} (index={})",
            self.instruction_index, tag, self.program_id, self.program_id_index,
        )?;
        writeln!(
            f,
            "    Data ({} bytes): {}",
            self.data.len(),
            to_hex(&self.data),
        )?;
        writeln!(f, "    Accounts ({}):", self.accounts.len())?;
        for acct in &self.accounts {
            let flags = match (acct.is_signer, acct.is_writable) {
                (true, true) => "SIGNER WRITABLE",
                (true, false) => "SIGNER READONLY",
                (false, true) => "WRITABLE",
                (false, false) => "READONLY",
            };
            let label = acct
                .label
                .as_deref()
                .map(|l| format!(" ({})", l))
                .unwrap_or_default();
            writeln!(
                f,
                "      #{:<2} [{}] {}{}",
                acct.index, flags, acct.pubkey, label,
            )?;
        }

        if let Some((fill_ix, analysis)) = &self.fill {
            writeln!(f, "    --- Fill Details ---")?;
            writeln!(f, "    Taker side:      {}", fill_ix.taker_side)?;
            writeln!(f, "    Amount in:       {} atoms", fill_ix.amount_in_atoms)?;
            writeln!(f, "    Expire at:       {}", fill_ix.params.expire_at)?;
            writeln!(f, "    Tick size (qpb): {}", fill_ix.params.tick_size_qpb)?;
            writeln!(f, "    Lot size (base): {}", fill_ix.params.lot_size_base)?;
            writeln!(f, "    Levels ({}):", fill_ix.params.levels.len())?;
            for (i, lvl) in fill_ix.params.levels.iter().enumerate() {
                writeln!(
                    f,
                    "      #{}: px_ticks={}, qty_lots={}",
                    i, lvl.px_ticks, lvl.qty_lots,
                )?;
            }
            if let Some(mints) = &self.fill_mints {
                writeln!(f, "    --- Fill Mints ---")?;
                writeln!(f, "    Input mint:      {}", mints.input_mint)?;
                writeln!(f, "    Output mint:     {}", mints.output_mint)?;
                writeln!(f, "    Base mint:       {}", mints.base_mint)?;
                writeln!(f, "    Quote mint:      {}", mints.quote_mint)?;
            }
            writeln!(f, "    --- Sweep Analysis ---")?;
            writeln!(
                f,
                "    Amount spent:    {} atoms",
                analysis.amount_spent_atoms
            )?;
            writeln!(
                f,
                "    Amount out:      {} atoms",
                analysis.amount_out_atoms
            )?;
            writeln!(f, "    VWAP (ticks):    {}", analysis.vwap_ticks)?;
            writeln!(f, "    Levels consumed: {}", analysis.levels_consumed)?;
            writeln!(f, "    Total lots:      {}", analysis.total_lots_filled)?;
            writeln!(
                f,
                "    Effective price: {:.6} quote-atoms/base-atom",
                analysis.effective_price()
            )?;
        }

        Ok(())
    }
}
