//! Off-chain validation that mirrors the on-chain `MakerAppearsInOtherInstruction` check.

use crate::transaction::DecodedMessage;

/// Result of checking whether a pubkey is used exclusively in fill instructions.
#[derive(Debug, Clone)]
pub struct ExclusivityReport {
    /// The pubkey that was checked.
    pub pubkey: String,
    /// Instruction indices where this pubkey participates in a fill.
    pub fill_instruction_indices: Vec<usize>,
    /// Instruction indices where this pubkey appears but NO fill was detected.
    pub non_fill_instruction_indices: Vec<usize>,
    /// Whether an account is still a lookup-table placeholder, which can hide a second fill.
    pub has_unresolved_accounts: bool,
}

impl ExclusivityReport {
    /// Returns `true` if the pubkey is found in exactly one fill instruction
    /// and does **not** appear in any non-fill instruction (on-chain guard 6005),
    /// and every account of the transaction is known.
    pub fn is_exclusive(&self) -> bool {
        self.fill_instruction_indices.len() == 1
            && self.non_fill_instruction_indices.is_empty()
            && !self.has_unresolved_accounts
    }
}

impl std::fmt::Display for ExclusivityReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_exclusive() {
            write!(
                f,
                "✓ {} appears exclusively in fill instruction(s) {:?}",
                self.pubkey, self.fill_instruction_indices,
            )
        } else if self.has_unresolved_accounts {
            write!(
                f,
                "✗ {} cannot be checked: the transaction has unresolved lookup-table accounts",
                self.pubkey,
            )
        } else if self.fill_instruction_indices.is_empty() {
            write!(f, "✗ {} not found in any fill instruction", self.pubkey)
        } else if self.fill_instruction_indices.len() > 1 {
            write!(
                f,
                "✗ {} appears in {} fill instructions {:?}; exactly one is allowed",
                self.pubkey,
                self.fill_instruction_indices.len(),
                self.fill_instruction_indices,
            )
        } else {
            write!(
                f,
                "✗ {} appears in fill instruction(s) {:?} but ALSO in non-fill instruction(s) {:?}",
                self.pubkey, self.fill_instruction_indices, self.non_fill_instruction_indices,
            )
        }
    }
}

/// Check whether a public key (base-58) appears exclusively in a single
/// instruction that contains a `fill_exact_in`, once, inside its fill account block. Only the RFQ v2 program (direct)
/// and the Jupiter program (embedded) instructions count as fills.
///
/// This mirrors the on-chain `MakerAppearsInOtherInstruction` validation:
/// the maker's token accounts must only be referenced by the fill instruction,
/// not by other route legs or programs in the transaction.
///
/// Call [`resolve_address_lookups`](crate::resolve_address_lookups) with all lookup tables of the
/// message first: no pubkey is exclusive while an account is unknown.
///
/// **Note:** For CPI fills (e.g. via Jupiter), the entire Jupiter instruction
/// is treated as "the fill instruction" because account resolution happens at
/// the top-level compiled instruction boundary.
pub fn check_fill_exclusivity(message: &DecodedMessage, pubkey: &str) -> ExclusivityReport {
    let mut fill_indices = Vec::new();
    let mut non_fill_indices = Vec::new();

    for ix in &message.instructions {
        let mut matches = ix.accounts.iter().filter(|a| a.pubkey == pubkey);
        let Some(first) = matches.next() else {
            continue;
        };
        // Fill usage: exactly one occurrence, inside the labeled fill block.
        let only_in_fill_block = matches.next().is_none() && first.label.is_some();
        if ix.fill.is_some() && only_in_fill_block {
            fill_indices.push(ix.instruction_index);
        } else {
            non_fill_indices.push(ix.instruction_index);
        }
    }

    let mut accounts = message.instructions.iter().flat_map(|ix| &ix.accounts);
    ExclusivityReport {
        pubkey: pubkey.to_string(),
        fill_instruction_indices: fill_indices,
        non_fill_instruction_indices: non_fill_indices,
        // Base-58 has no `]`, so only `LookupWritable[N]` and `LookupReadonly[N]` end like this
        has_unresolved_accounts: accounts.any(|a| a.pubkey.ends_with(']')),
    }
}
