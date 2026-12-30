//! # fill-decoder
//!
//! Decoder and analysis utilities for RFQ v2 `fill_exact_in` transactions on Solana.

pub mod aggregator;
pub mod analysis;
pub mod decode;
pub mod error;
pub mod lookups;
pub mod transaction;
pub mod types;
pub mod validation;
pub use error::{FillDecoderError, Result};

pub use types::{FillAnalysis, FillExactInInstruction, FillExactInParams, FillMints, Level, Side};

pub use decode::{
    decode_fill_instruction, is_fill_exact_in, FILL_ACCOUNT_LABELS, FILL_EXACT_IN_ACCOUNT_COUNT,
    FILL_EXACT_IN_DISCRIMINATOR, RFQ_V2_PROGRAM_ID,
};

pub use analysis::analyze_fill;

pub use aggregator::{decode_jupiter_rfq_fill, JUPITER_PROGRAM_ID};

pub use transaction::{
    decode_transaction_base64, decode_transaction_bytes, AddressTableLookup, DecodedInstruction,
    DecodedMessage, DecodedTransaction, MessageHeader, MessageVersion, ResolvedAccount,
};

pub use validation::{check_fill_exclusivity, ExclusivityReport};

pub use lookups::{parse_lookup_table_addresses, resolve_address_lookups, LookupTableMap};

#[cfg(test)]
mod tests {
    use super::*;

    /// Build minimal fill_exact_in instruction data for testing.
    fn build_instruction_data(
        side: Side,
        amount_in: u64,
        expire_at: u64,
        tick_size_qpb: u64,
        lot_size_base: u64,
        levels: &[(u64, u64)],
    ) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&FILL_EXACT_IN_DISCRIMINATOR);
        data.push(side as u8);
        data.extend_from_slice(&amount_in.to_le_bytes());
        data.extend_from_slice(&expire_at.to_le_bytes());
        data.extend_from_slice(&tick_size_qpb.to_le_bytes());
        data.extend_from_slice(&lot_size_base.to_le_bytes());
        data.extend_from_slice(&(levels.len() as u32).to_le_bytes());
        for (px, qty) in levels {
            data.extend_from_slice(&px.to_le_bytes());
            data.extend_from_slice(&qty.to_le_bytes());
        }
        data
    }

    #[test]
    fn test_discriminator_check() {
        let data = build_instruction_data(Side::Bid, 0, 0, 1, 1, &[]);
        assert!(is_fill_exact_in(&data));
        assert!(!is_fill_exact_in(&[0u8; 8]));
        assert!(!is_fill_exact_in(&[0u8; 4]));
    }

    #[test]
    fn test_decode_roundtrip() {
        let levels = vec![(100, 50), (105, 30)];
        let data = build_instruction_data(Side::Ask, 1_000_000, 999, 1_000, 1_000_000, &levels);

        let ix = decode_fill_instruction(&data).unwrap();
        assert_eq!(ix.taker_side, Side::Ask);
        assert_eq!(ix.amount_in_atoms, 1_000_000);
        assert_eq!(ix.params.expire_at, 999);
        assert_eq!(ix.params.tick_size_qpb, 1_000);
        assert_eq!(ix.params.lot_size_base, 1_000_000);
        assert_eq!(ix.params.levels.len(), 2);
        assert_eq!(ix.params.levels[0].px_ticks, 100);
        assert_eq!(ix.params.levels[0].qty_lots, 50);
        assert_eq!(ix.params.levels[1].px_ticks, 105);
        assert_eq!(ix.params.levels[1].qty_lots, 30);
    }

    // SOL/USDC example: lot_size_base = 1 (raw), tick_size_qpb = 1
    // Taker buys SOL with 500 USDC atoms worth, best ask px_ticks = 100
    // price_per_lot = 100 * 1 = 100 quote-atoms per lot
    // affordable lots = 500 / 100 = 5
    // base out = 5 * 1 = 5 base-atoms
    #[test]
    fn test_analyze_bid_single_level() {
        let data = build_instruction_data(
            Side::Bid,
            500,  // 500 quote-atoms in
            9999, // expire_at
            1,    // tick_size_qpb
            1,    // lot_size_base (raw)
            &[(100, 10)],
        );
        let ix = decode_fill_instruction(&data).unwrap();
        let analysis = analyze_fill(&ix).unwrap();

        assert_eq!(analysis.taker_side, Side::Bid);
        assert_eq!(analysis.amount_spent_atoms, 500);
        assert_eq!(analysis.amount_out_atoms, 5);
        assert_eq!(analysis.total_lots_filled, 5);
        assert_eq!(analysis.vwap_ticks, 100);
        assert_eq!(analysis.levels_consumed, 1);
    }

    // Multi-level bid: 2 ask levels at different prices
    #[test]
    fn test_analyze_bid_multi_level() {
        // 1000 quote-atoms, two levels:
        //   level 0: px=100, qty=5  → spend 500, get 5 lots
        //   level 1: px=200, qty=5  → spend 400 (afford 2), get 2 lots
        // total spent = 900, remaining = 100, out = 7 lots = 7 atoms
        let data = build_instruction_data(
            Side::Bid,
            1000,
            9999,
            1, // tick_size_qpb
            1, // lot_size_base
            &[(100, 5), (200, 5)],
        );
        let ix = decode_fill_instruction(&data).unwrap();
        let analysis = analyze_fill(&ix).unwrap();

        assert_eq!(analysis.amount_spent_atoms, 900);
        assert_eq!(analysis.amount_out_atoms, 7);
        assert_eq!(analysis.total_lots_filled, 7);
        assert_eq!(analysis.levels_consumed, 2);
        // VWAP = (100*5 + 200*2) / 7 = 900/7 = 128 (integer division)
        assert_eq!(analysis.vwap_ticks, 128);
    }

    // Ask side: taker sells base, receives quote
    #[test]
    fn test_analyze_ask_single_level() {
        // Taker sells 10 base-atoms, lot_size = 2, so 5 lots available
        // Bid level: px=50, qty=10 → take 5 lots
        // quote out = 5 * (50 * 1) = 250
        let data = build_instruction_data(
            Side::Ask,
            10,   // 10 base-atoms in
            9999, // expire_at
            1,    // tick_size_qpb
            2,    // lot_size_base
            &[(50, 10)],
        );
        let ix = decode_fill_instruction(&data).unwrap();
        let analysis = analyze_fill(&ix).unwrap();

        assert_eq!(analysis.taker_side, Side::Ask);
        assert_eq!(analysis.amount_spent_atoms, 10);
        assert_eq!(analysis.amount_out_atoms, 250);
        assert_eq!(analysis.total_lots_filled, 5);
        assert_eq!(analysis.vwap_ticks, 50);
    }

    #[test]
    fn test_effective_price_bid() {
        let data = build_instruction_data(Side::Bid, 500, 9999, 1, 1, &[(100, 10)]);
        let ix = decode_fill_instruction(&data).unwrap();
        let analysis = analyze_fill(&ix).unwrap();

        // Paid 500 quote-atoms for 5 base-atoms → price = 100.0
        assert!((analysis.effective_price() - 100.0).abs() < f64::EPSILON);
    }

    // ---- Transaction / Message decoding tests ----

    /// Real transaction from Solana mainnet containing a fill_exact_in instruction.
    const REAL_TX_BASE64: &str = "AsPqw9SAB7rMKDuWgFVxTnfagAj/mSIwuKrYVM3csciSD2HOcJfht8nYL9sARghcVsJlxtTT0uaudrmCDEV1PwkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBg7KTUteDZUF9eqHCzJvdWHUARq8NQU4DIdyCSngydvcb3bk5le5izsp4223iXZnE4grlusUmzXQL4KHUihpkIa4ZNs5dmgwxMyL/IfP1O5Ac9iAQLnbqGpcsdM0PwusuV3sGjl7eLbP6JfIktH4I1aEAyciR2HwKu4QXwEGaOhOz2Hiyz7h80+tj7g8An6p3AGnu96N6DCinehLp7TnorlL9sMrLW9QqpZr3Vb5mV0mnsAM1mxk/2i/SD2e+0t5s5TXDN1sPYOMmaxV5QajzizK3Ud8JdMKkPML/GYipWTOIZRVvlKNhT2MVZBGmyT2HRRgChORTrPsbIfA4a0nvrlLAwZGb+UhFzL/7K26csOb57yM5bvF9xJrLEObOkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAR51VvyMcBu7nTFbs5oFQf9sbLeo/SOUQKxzaJWvBOPBt324ddloZPZy+FGzut5rBy0he1fWzeROoz1hX7/AKmMlyWPTiSJ8bs9ECkUjg2DC1oTmdr/EIQEjnvY2+n4WQnk1I8BnjipjWjfEIVY5ELgMj6qznalm0dryLHTf7MuPFxhbWYWCgjj9eAH/Sz/1aYw9GQui88WwYxH3hd9dvYHCAAFAtmOAwAIAAkDzPEfAAAAAAAJAgACDAIAAADwSlABAAAAAAoFAgAZCwkJk/F7ZPSErnb/DAYAAwAdCQsBAQo0AAIDGR0LCwoaCg4NAAECBAUGGRsLCyAhACIWBwQXGBcYGAsgCh4AHw8HAxAREgsTFBUKHGO7ZPrMMcSvFAAtMQEAAAAAYHrfdQAAAABkAAoAAAADAAAAeAEsAAAAqG+UaQAAAAABAAAAAAAAAOgDAAAAAAAAAQAAAGMAAAAAAAAAQEIPAAAAAAAQJwABaAAQJwECGhAnAgMLAwIAAAEJAym/lQcqT78E33F1k+c4vMwhJygVwkcagNn59VWw1IQlASQEFwAoAV0T1DATNHXpX/sFnj+G3qAzHNFlFcd3JmJW5UXLSEmBB7Swr6yxXbIDrlmz4k8+KpZXHoZ2stouSFQQDE0nTzzoyEvg3OKGj8kaqe0DAQYEAwMCAA==";

    #[test]
    fn test_decode_real_transaction() {
        let tx = decode_transaction_base64(REAL_TX_BASE64).unwrap();

        // 2 signatures (one real, one placeholder)
        assert_eq!(tx.signatures.len(), 2);
        assert!(tx.signatures[0].starts_with("4vBpXi9zG"));

        let msg = &tx.message;
        assert_eq!(msg.version, MessageVersion::V0);
        assert_eq!(msg.header.num_required_signatures, 2);
        assert_eq!(msg.header.num_readonly_signed_accounts, 1);
        assert_eq!(msg.header.num_readonly_unsigned_accounts, 6);
        assert_eq!(msg.account_keys.len(), 14);

        // Should have multiple instructions
        assert!(msg.instructions.len() >= 2);

        // Find the instruction containing embedded fill_exact_in params
        // (called via CPI from Jupiter, not a standalone instruction)
        let fill_ix = msg
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find embedded fill_exact_in params in a Jupiter instruction");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        // Verify decoded fill parameters
        assert!(fill.amount_in_atoms > 0);
        assert!(fill.params.tick_size_qpb > 0);
        assert!(fill.params.lot_size_base > 0);
        assert!(!fill.params.levels.is_empty());

        // Verify analysis ran successfully
        assert!(analysis.amount_out_atoms > 0);
        assert!(analysis.vwap_ticks > 0);
        assert!(analysis.levels_consumed > 0);

        // Print the full decoded output for manual inspection
        println!("{}", tx);
    }

    // ---- Second real transaction: A3QA token → USDC fill ----

    /// Real transaction (message hash) from Solana mainnet: taker sells A3QA token for USDC.
    /// Tx sig: 2gHWdMvw1bYLq63P9FQ3GfhvVBQjibdZtkPRCiQ9r2wS4fkJphsMzN5K9gTohhcFxtyynytqWrcLXtPxZrjbZq3q
    /// On-chain log: side=Ask, amount_in=4000000, amount_out=799960, vwap_ticks=199990
    /// This is the pre-signing form (second signature is zeroed out).
    const REAL_TX2_BASE64: &str = "AlPlBOM0/PJtMdGe0Umk2ZL+l83VLIZlnto+clZr77+LZpMHjFOMhyn8d9paVwW2MUB5yfiVF9rQoqDX+HdVZgQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBQuWmpufqjVYZfnyuFyDIYJfGWS2mAfjxKCUSfgP6ocw/3bk5le5izsp4223iXZnE4grlusUmzXQL4KHUihpkIa4FRxK4rsywvjpGrtIXvcwlTqIfhWBjuSSKYumfXogybHMphZItU08AEZ6ahGHYgLn6pzxnUhwhDZJYTR1tfeVfdtjecj/osn4Wsppt6OzLN+qBRRBwfnZU+16g1g0LNZ01wzdbD2DjJmsVeUGo84syt1HfCXTCpDzC/xmIqVkziGGVoqJoXHQv3NrqnA8ud4Fpk5exDk5GSvBfPxu23BzewMGRm/lIRcy/+ytunLDm+e8jOW7xfcSayxDmzpAAAAACeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4EedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwan1RcYe9FmNdrUBFX9wsDBJMaPIVZ1pdu6y18IAAAASNIEZ4DY6P0pwzwN89l81A/PZUIvzSKvmhMEoq6GJccDBwAFAjrVAAAHAAkDQCsAAAAAAAAJFwACAwYMDg4JCwkIAAECAwQFBgwODgoNWLtk+swxxK8UAAk9AAAAAADYNAwAAAAAADIAAAAAAAEAAAB4ASwAAACVbp1pAAAAAAEAAAAAAAAAQEIPAAAAAAABAAAANg0DAAAAAADoAwAAAAAAABAnAAEBKb+VBypPvwTfcXWT5zi8zCEnKBXCRxqA2fn1VbDUhCUABAAoAhQ=";

    #[test]
    fn test_decode_real_transaction_2() {
        let tx = decode_transaction_base64(REAL_TX2_BASE64).unwrap();

        // 2 signatures (first real, second zeroed placeholder)
        assert_eq!(tx.signatures.len(), 2);

        let msg = &tx.message;
        assert_eq!(msg.version, MessageVersion::V0);
        assert_eq!(msg.header.num_required_signatures, 2);
        assert_eq!(msg.header.num_readonly_signed_accounts, 1);
        assert_eq!(msg.header.num_readonly_unsigned_accounts, 5);
        assert_eq!(msg.account_keys.len(), 11);

        // 3 instructions: ComputeBudget × 2 + Jupiter route
        assert_eq!(msg.instructions.len(), 3);

        // Find the instruction containing embedded fill_exact_in params
        let fill_ix = msg
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find embedded fill_exact_in in Jupiter route instruction");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        // On-chain log says: side=Ask, amount_in=4000000, amount_out=799960, vwap_ticks=199990
        assert_eq!(fill.taker_side, Side::Ask);
        assert_eq!(fill.amount_in_atoms, 4_000_000);
        assert_eq!(fill.params.tick_size_qpb, 1);
        assert_eq!(fill.params.lot_size_base, 1_000_000);
        assert_eq!(fill.params.levels.len(), 1);
        assert_eq!(fill.params.levels[0].px_ticks, 199_990);
        assert_eq!(fill.params.levels[0].qty_lots, 1_000);

        assert_eq!(analysis.taker_side, Side::Ask);
        assert_eq!(analysis.amount_in_atoms, 4_000_000);
        assert_eq!(analysis.amount_spent_atoms, 4_000_000);
        assert_eq!(analysis.amount_out_atoms, 799_960);
        assert_eq!(analysis.vwap_ticks, 199_990);
        assert_eq!(analysis.levels_consumed, 1);
        assert_eq!(analysis.total_lots_filled, 4);

        // Print full decoded output for inspection
        println!("{}", tx);
    }

    // ---- Validation tests ----

    #[test]
    fn test_fill_exclusivity_real_tx() {
        let mut msg = decode_transaction_base64(REAL_TX2_BASE64).unwrap().message;

        // Maker accounts from the fill_exact_in (positions 4 and 5 in the IDL):
        let maker_base = "FmQGEXvc2houbBgw1HVPYf7gA6JBxzhCMUQWK1tky7B9";
        let maker_quote = "FUU2uSdMnTVcZWesD5Fen8AJUs7mSMdnM6qKMUCnqVw6";
        let fill_authority = "917Yp1mesMs14d32kDwH4uNocdhuB67QzzaYKezkjy4B";

        // The transaction uses the entries 0, 2, 20 and 40 of its table. As long as one of them is
        // unknown, it can hide a second fill.
        let table = msg.address_table_lookups[0].account_key.clone();
        for (known_entries, exclusive) in [(0, false), (40, false), (41, true)] {
            let entries = vec!["11111111111111111111111111111111".to_string(); known_entries];
            resolve_address_lookups(&mut msg, &LookupTableMap::from([(table.clone(), entries)]));
            for key in [maker_base, maker_quote, fill_authority] {
                let report = check_fill_exclusivity(&msg, key);
                assert_eq!(report.is_exclusive(), exclusive, "{report}");
                assert_eq!(report.fill_instruction_indices, vec![2]);
            }
        }
    }

    #[test]
    fn test_fill_exclusivity_non_existent_key() {
        let tx = decode_transaction_base64(REAL_TX2_BASE64).unwrap();
        let msg = &tx.message;

        let report = check_fill_exclusivity(msg, "11111111111111111111111111111111");
        assert!(!report.is_exclusive());
        assert!(report.fill_instruction_indices.is_empty());
        assert!(report.non_fill_instruction_indices.is_empty());
    }

    #[test]
    fn test_fill_exclusivity_user_key_not_exclusive() {
        // The taker appears twice in the Jupiter instruction (transfer authority
        // and the fill block's `user`), so it is not a single-use fill account.
        let tx = decode_transaction_base64(REAL_TX2_BASE64).unwrap();
        let user = "B8ttfFCJRyJivDLn19Q6uvndVCssTwkokLAgz22vyo1Q";
        let report = check_fill_exclusivity(&tx.message, user);
        assert!(!report.is_exclusive(), "user: {}", report);
        assert_eq!(report.non_fill_instruction_indices, vec![2]);
    }

    #[test]
    fn test_unparseable_route_plan_yields_no_fill() {
        let unknown_step = vec![255u8, 0x10, 0x27, 1, 2]; // no step type has number 255
        let data = route_v2_data(&[rfq_route_step(), unknown_step], &[]);
        let tx = decode_jupiter_tx(rfq_block_accounts(), data);
        assert!(tx.message.instructions[0].fill.is_none());
    }

    // ---- FillMints tests ----

    #[test]
    fn test_fill_mints_from_base_quote_bid() {
        // Bid: taker pays quote, receives base
        let m = FillMints::from_base_quote("BASE".into(), "QUOTE".into(), Side::Bid);
        assert_eq!(m.input_mint, "QUOTE");
        assert_eq!(m.output_mint, "BASE");
        assert_eq!(m.base_mint, "BASE");
        assert_eq!(m.quote_mint, "QUOTE");
    }

    #[test]
    fn test_fill_mints_from_base_quote_ask() {
        // Ask: taker pays base, receives quote
        let m = FillMints::from_base_quote("BASE".into(), "QUOTE".into(), Side::Ask);
        assert_eq!(m.input_mint, "BASE");
        assert_eq!(m.output_mint, "QUOTE");
        assert_eq!(m.base_mint, "BASE");
        assert_eq!(m.quote_mint, "QUOTE");
    }

    #[test]
    fn test_fill_mints_embedded_real_tx_2() {
        // REAL_TX2: route_v2 single-step, Ask, taker sells A3QA for USDC.
        // Mints are read directly from the embedded fill_exact_in account
        // block (positions 6 and 7), not from the route's source/destination.
        let tx = decode_transaction_base64(REAL_TX2_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find fill");

        let mints = fill_ix.fill_mints.as_ref().expect("fill_mints populated");

        // Base = A3QA (static key); quote (USDC) sits in the ALT and surfaces
        // as a placeholder pre-RPC-resolution.
        assert_eq!(
            mints.base_mint,
            "A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"
        );
        assert!(
            mints.quote_mint.starts_with("LookupReadonly["),
            "expected lookup placeholder, got {}",
            mints.quote_mint
        );
        // taker_side=Ask → input = base, output = quote
        assert_eq!(mints.input_mint, mints.base_mint);
        assert_eq!(mints.output_mint, mints.quote_mint);
    }

    #[test]
    fn test_fill_mints_embedded_real_tx_1() {
        // REAL_TX1 is a 3-leg parallel split. The instructions sysvar lives in
        // an ALT here, exercising the lookup-placeholder branch of the block
        // validator.
        let tx = decode_transaction_base64(REAL_TX_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find fill");
        assert!(fill_ix.fill_mints.is_some());
    }

    /// USDT → USDC fill embedded as the first leg of a 2-step Jupiter route
    /// (USDT → USDC → SOL). The route's destination_mint is wSOL but the
    /// RFQ leg's actual base_mint is USDC — verifies the resolver reads
    /// from the embedded fill block, not the route's source/dest.
    const REAL_TX3_BASE64: &str = "AhcA6+ZC1kWvFdDjlDTqW2dIcjvtninQs4TPOCM8AYtjf9P+8Jxj6ljR3Zvlt3d61kPMcorJZ/7C6WEIHZGJ0AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBg0CiOE7jnRYBkI7XU7ZH3QKA/aGNdP+1qa0dVADNmPABsOAvIYcfaKJKbntsRZhkmE5z6xpVI3UbVOSlAkYpnljM9OKLuF/OLQ/lmpeTEGZEe43VqDC0mQoim65HePWwfRQzh2vMinR51RMtSBehc2T2HaUHHRVhiAQUKpftXyPLHuLntEEYI0LF0BkR8R+qu33k4W2mmtaihzBna5tNajvwv+YF9CXF3oPUYQ0JkGwRP3YyqgVzK9NAQ3Wwl0Mu93o2uD9m/1rpADKOjC3fE4vE5OOe1sMPA4ZuYhhVxvpFoyXJY9OJInxuz0QKRSODYMLWhOZ2v8QhASOe9jb6fhZAwZGb+UhFzL/7K26csOb57yM5bvF9xJrLEObOkAAAADOAQ5gr+2yJxe9YxkvVBRaP5ZaM7uC0scCnrLOHiCCZAnk1I8BnjipjWjfEIVY5ELgMj6qznalm0dryLHTf7MuBHnVW/IxwG7udMVuzmgVB/2xst6j9I5RArHNola8E48G3fbh12Whk9nL4UbO63msHLSF7V9bN5E6jPWFfv8AqTga1+fLePEE5rAEWLsmL0x75DCVIsTabIoie7gTRhGKBggABQIYEgMACAAJA+NnBgAAAAAACwUGABUMEQmT8Xtk9ISudv4HBgADABMRDAEBCyUAAgYJFQwMCxILDQoAAQMCBAUTCQwMFxgWEAAODwYDFRMMDBcUXrtk+swxxK8UmJKYAAAAAADnua8GAAAAABYAAgAAAAIAAAB4ACwAAAAOwftpAAAAAAEAAAAAAAAAQEIPAAAAAAABAAAAcEEPAAAAAAAKAAAAAAAAABAnAAFZABAnAQIMAwYAAAEJAim/lQcqT78E33F1k+c4vMwhJygVwkcagNn59VWw1IQlAScFEwAoARd5QE4t+Dvx0UlyGT++v3V9s/1gQI0crEMfwbwNXZBmFgPfF9sDFuHc";

    #[test]
    fn test_fill_mints_embedded_multi_step_route() {
        // 2-step sequential route, USDT → USDC → SOL. RFQ is leg 1 (USDT→USDC).
        // Pre-RPC: USDT is a static key, USDC is in an ALT.
        let tx = decode_transaction_base64(REAL_TX3_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find fill");

        let mints = fill_ix.fill_mints.as_ref().expect("fill_mints populated");

        // USDT (Tether) is a static account key in this tx.
        assert_eq!(
            mints.quote_mint,
            "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB"
        );
        // USDC lives in the ALT — placeholder until RPC resolution.
        assert!(
            mints.base_mint.starts_with("LookupReadonly["),
            "expected lookup placeholder for USDC base_mint, got {}",
            mints.base_mint
        );
        // taker_side=Bid → input = quote (USDT), output = base (USDC)
        assert_eq!(mints.input_mint, mints.quote_mint);
        assert_eq!(mints.output_mint, mints.base_mint);
    }

    #[test]
    fn test_embedded_fill_accounts_are_labeled() {
        // Verify the 11 fill_exact_in accounts get labeled inside the parent
        // (Jupiter route) instruction.
        let tx = decode_transaction_base64(REAL_TX2_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find fill");

        let labels: Vec<&str> = fill_ix
            .accounts
            .iter()
            .filter_map(|a| a.label.as_deref())
            .collect();
        assert_eq!(labels.len(), FILL_EXACT_IN_ACCOUNT_COUNT);
        assert_eq!(labels[0], "user");
        assert_eq!(labels[1], "fill_authority");
        assert_eq!(labels[6], "base_mint");
        assert_eq!(labels[7], "quote_mint");
        assert_eq!(labels[10], "instructions_sysvar");
    }

    /// 4-step Jupiter route_v2 where the RFQ leg sits mid-chain
    /// (input_index = 2, fed by an upstream RaydiumClmm step's output).
    const REAL_TX4_BASE64: &str = "AuqP2BRrYGvIj/W7IBvvHyVEx/Wcz0Wm0CaCKATCWu8p6pZGezgaDdrWsRow7IJ0eqSa1uAb9AngHuRSL6NwWQkVNwTug9FqMeZW3bHCLaKYjnEF/eg8qCJEkJGz2O4sP3NRjTumDDEAI1m5Hn47x1FTmIyKYB7KxvwfjRgrQwsDgAIBBhIXivRTIfL2uclOoIDaVlBRpbZc0/1vt/0tfj2F5/QWGcOAvIYcfaKJKbntsRZhkmE5z6xpVI3UbVOSlAkYpnljIX3c5GeIjZQcJMPv+W9LORUt/YNNiYuyDC5Va3cg7p1YQqAVCY/gBTNjDhUjvsFmo9dtqaQsQOlQPBLYpWjpplzPNY+qGCNzKDGfvcpquLUNmZGsvm3fcwmDcTz0Gcq8e4ue0QRgjQsXQGRHxH6q7feThbaaa1qKHMGdrm01qO+PPTr71nYMqeKudzQr8hwkyc5nl/ZBHKqHn+WoZzDRHotko3tr+j4T3bf58aiXZfUv+dBChleWTWDBjxOB/BORjV2jRG3lLHpikQscgXyH/fbz98hlrGb2KJ2mI0wuGJGvvWBkXYRoVQrowF+Qj0uxxf4glrSiRkPLjfRw11+Zl9NvPqZ7il6X2pDA57IZpJ4hICBvo5Lb9BnL7zRf9rw86zUZxt7gqJneytRCD2WD/g7IaVAM5kiJ4AsS6/qnnbwDBkZv5SEXMv/srbpyw5vnvIzlu8X3EmssQ5s6QAAAALw1n9V4Uh7ztRZFBlw3IE5nZpsKp/d96y1JFGAScORfCeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4EedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwan1RcYe9FmNdrUBFX9wsDBJMaPIVZ1pdu6y18IAAAABt324ddloZPZy+FGzut5rBy0he1fWzeROoz1hX7/AKkwCSNhP6lRiaATYvHGYgVAlrUDkQIVTEOdi7Tlpw7JAwUMAAUCalgEAAwACQMEEQQAAAAAAA8FCQAjER8Jk/F7ZPSErnb3Dz4ACgYqDRERDyAPCyURESQAEiojChQJFQcCCBMpACgaCgMZGx4RHRwPDgABCQMEBSMhEREQJxEWJhcYCQYAImm7ZPrMMcSvFAAw7326AgAAY2YXEwAAAABkAAoAAAAEAAAALwEANxEAAxrZFQACeAAsAAAAgKwBagAAAAABAAAAAAAAAICWmAAAAAAAAQAAAJ6KDgAAAAAACgAAAAAAAAAQJwIDaRAnAwQRAwkAAAEJBCm/lQcqT78E33F1k+c4vMwhJygVwkcagNn59VWw1IQlAAUTACgBF3e1Hwi9jFUGJi6HHxxyBS+upOGzy/UKPjOBDttDtzudBFg+WTsCNj3FowmaMdRo5uFCzdySENNYqALhvJ3Zs7YaaCHuvsvC5AMoJCcCGRf10YNGzrwO3aesPuetei3vDGJDYVRvEkiu3YQxk0PsAwZUUFVvcFcDAwQc";

    #[test]
    fn test_mid_chain_rfq_leg_does_not_inherit_route_in_amount() {
        let tx = decode_transaction_base64(REAL_TX4_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find embedded fill in Jupiter route_v2");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        assert_eq!(fill.taker_side, Side::Bid);
        assert_eq!(fill.amount_in_atoms, 0);
        assert_eq!(fill.params.tick_size_qpb, 1);
        assert_eq!(fill.params.lot_size_base, 10_000_000);
        assert_eq!(fill.params.levels.len(), 1);
        assert_eq!(fill.params.levels[0].px_ticks, 952_990);
        assert_eq!(fill.params.levels[0].qty_lots, 10);

        assert_eq!(analysis.amount_in_atoms, 0);
        assert_eq!(analysis.amount_spent_atoms, 0);
        assert_eq!(analysis.amount_out_atoms, 0);
        assert_eq!(analysis.levels_consumed, 0);
        assert_eq!(analysis.total_lots_filled, 0);
    }

    /// Tx sig: 3F35sV3LmhrtqRTUUMnEAiSdBf8e4pjrjb6h29xpU7ChYr3sTAhM1bYyPJozPNfHV5qe4BfTCc7HPD8WFNNjDrwD
    const REAL_TX5_BASE64: &str = "AnAjV0b0u7heGiPJNLiygSyqeHvahqWK0nlzB3TMRxJJVLOX9wxc4nKLaa5aYUV9YcDIy3pvTPLkvtPAQrr8PgwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBRHX6YjW56lQwn+O17i7jjcjzC1eF63s8vP6w8CsNV9uBMOAvIYcfaKJKbntsRZhkmE5z6xpVI3UbVOSlAkYpnljMbgl6izdcZKG3L7tA0dDY1cE9t0qQ3lgLZbIED0jQNsyi8boMOin2qmKB+86DcC5AmP6yoMNUdE878Dp/eeeej/ze4cazHXK6oSe4+/WDNxWVmKTxr2GfhW5j7S3Sx0OTEn8xSw6B4UnG4+WeCMjbgEvhnAFj0oscjRbCk1IVqVczzWPqhgjcygxn73Kari1DZmRrL5t33MJg3E89BnKvHuLntEEYI0LF0BkR8R+qu33k4W2mmtaihzBna5tNajvuEu3dNr1R3TS8gwOeHtFxlE+X1aRiLlCabfFf4Xu6dvCkhdM+2kiT54U4225DhuscXLXJ66a2pXi7fir1acrx91ZL55tRxnYTx7WNVa7qyePbVB8wqdAssrLg9oEF+/F8Yfsh9H3Rcs6AzhKJqae2gyi0aoPQeQkFjd+kf9bXTEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMGRm/lIRcy/+ytunLDm+e8jOW7xfcSayxDmzpAAAAACeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4EedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpcaE+wD9JyP4GcMx1Xto/W7wWXcZkMd7JG5h6mbCJ+I4GDQAFAu94AwANAAkDAAAAAAAAAAAPBQIAIBAMCZPxe2T0hK52/w9GAAoFHiIQEA8dDw4AAQIKBgcgHhAQIygAKRoIChscGxwcECMlIQ8nECEmABcgJQIZCBgDBAkWJBEMExUSFAIFABAgECIjH2q7ZPrMMcSvFANjnwIAAAAAD2CgAgAAAAAAAAAAAAAEAAAAeAAsAAAAGXYVagAAAAABAAAAAAAAAICWmAAAAAAAAQAAAHMHDQAAAAAAMgAAAAAAAADqJQADaAAmAQACLwAAECcCA5oQJwMEEAMCAAABCQwCAAsMAgAAAPEQAAAAAAAABCm/lQcqT78E33F1k+c4vMwhJygVwkcagNn59VWw1IQlAAUAKAIXFVEeco22aHXe6ued3Jm1CXy2P74xNcI96BRXmWGT5tpVBY6PjZOLA5KRjMJRwDIR3Tbag/HLEdZxTPfqLWdCCyd0nco65bHdIoy/BCcoLzADMiYs1fUEn7nGinHgFz2Y1Gr0z2SQYAtcxgTamGgKyJ2kcBgD3d9EAkne";

    #[test]
    fn test_first_leg_of_a_route_with_two_later_pools() {
        let tx = decode_transaction_base64(REAL_TX5_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find the embedded RFQ leg");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        assert_eq!(fill.taker_side, Side::Bid);
        // route_in (44,000,003) × bps (9706) / 10_000 — the amount that
        // actually flows into the RFQ leg, not the route's total input.
        assert_eq!(fill.amount_in_atoms, 42_706_402);
        assert_eq!(fill.params.tick_size_qpb, 1);
        assert_eq!(fill.params.lot_size_base, 10_000_000);
        assert_eq!(fill.params.levels.len(), 1);
        assert_eq!(fill.params.levels[0].px_ticks, 853_875);
        assert_eq!(fill.params.levels[0].qty_lots, 50);

        // Matches the on-chain `Fill executed` log.
        assert_eq!(analysis.amount_spent_atoms, 42_693_750);
        assert_eq!(analysis.amount_out_atoms, 500_000_000);
        assert_eq!(analysis.vwap_ticks, 853_875);
        assert_eq!(analysis.levels_consumed, 1);
        assert_eq!(analysis.total_lots_filled, 50);
    }

    /// Tx sig: 2p167rbza2AjoKXCMeA2SauuFYsaLK4RNy9sZD5DJpPD9KMhiT3BZM43TYPm6u22AgYLLiSBbM6W1YkwCxmoapH8
    const REAL_TX6_BASE64: &str = "AlqMoKcVaT8PWWVIcc/4IKUPOW69+K+MkY2Uv6D7JlvDSUCanNL1hpXHyHpJMxkbodh+/kzjRnjVgRWe8Kz8yAsAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBg0GXGniedCvdfyCSnwJK0Ofs2JmBoQNlbtMERORE6wYC8OAvIYcfaKJKbntsRZhkmE5z6xpVI3UbVOSlAkYpnljXM81j6oYI3MoMZ+9ymq4tQ2Zkay+bd9zCYNxPPQZyrx7i57RBGCNCxdAZEfEfqrt95OFtpprWoocwZ2ubTWo745BueiehHmGANK0I7QeI6KB1PrgzpJYnnbwCocrdNFP9bH3ut15aIgB5AlyMk70KmcRATrjkYJUhy+FHSQVD5QOexMv32RdwGY100l7UhFIP6wbtEZJB8Sr4EhLbPWZvwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwZGb+UhFzL/7K26csOb57yM5bvF9xJrLEObOkAAAAAJ5NSPAZ44qY1o3xCFWORC4DI+qs52pZtHa8ix03+zLvzRPaBBVZATz0rroahO1wI61P8hqEdH/zsFqzD6ggfDBHnVW/IxwG7udMVuzmgVB/2xst6j9I5RArHNola8E48G3fbh12Whk9nL4UbO63msHLSF7V9bN5E6jPWFfv8AqdFqDUwK/qLHqBCBpQbV9uEciXPAiwNtHiDbubxSu8YHBggABQLQcQUACAAJA3kQBwAAAAAABwIABQwCAAAA6RI10QAAAAALBQUAGgwHCZPxe2T0hK52/wtFAAUEGhgMDAsXCw0eAA8FBhAOGh0cGx8MDAoeABUGBBQWHRghGx8MDAoJAAEFBAIDGhgMDB8eABMFBBESGhggGx8MDAoZartk+swxxK8U+fQV0QAAAABvPeQRAAAAADIAAgAAAAQAAACXAHMSAAGXABAnAQR4ASwAAACMeRVqAAAAAAEAAAAAAAAAgJaYAAAAAAABAAAAnRENAAAAAAAyAAAAAAAAAAIDAASXAJsRAAQMAwUAAAEJBCm/lQcqT78E33F1k+c4vMwhJygVwkcagNn59VWw1IQlASUEACgCFzHdwSMw/1NhB0GAQ4JsVDmT9kfqH79wtmLGV4ArowmxA2ajaQVoaqRnZbUOH7fEvxv51OIjUNwzr2F9cdBp6WMK3CKAhTB7GSlRA+rv8QHy3UDLjSWiR7/tOMfA+EoPNrP1tz3kWPHSsN0YqYH6sKkDEhcUARM=";

    #[test]
    fn test_parallel_split_route_applies_bps_to_rfq_leg() {
        let tx = decode_transaction_base64(REAL_TX6_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find embedded RFQ leg in 4-step parallel split");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        assert_eq!(fill.taker_side, Side::Ask);
        // route_in (3,507,877,113) × bps (770) / 10_000 = 270,106,537.
        assert_eq!(fill.amount_in_atoms, 270_106_537);
        assert_eq!(fill.params.tick_size_qpb, 1);
        assert_eq!(fill.params.lot_size_base, 10_000_000);
        assert_eq!(fill.params.levels.len(), 1);
        assert_eq!(fill.params.levels[0].px_ticks, 856_477);
        assert_eq!(fill.params.levels[0].qty_lots, 50);

        // Matches the on-chain `Fill executed` log: 27 lots × 10M base atoms,
        // 27 lots × 856,477 quote atoms.
        assert_eq!(analysis.amount_spent_atoms, 270_000_000);
        assert_eq!(analysis.amount_out_atoms, 23_124_879);
        assert_eq!(analysis.vwap_ticks, 856_477);
        assert_eq!(analysis.levels_consumed, 1);
        assert_eq!(analysis.total_lots_filled, 27);
    }

    /// Tx sig: 58y3YPbpdeD6Py5VjjZt1NWvxvhgai9Tw2i4EZkFTiGWGWA6djY1w1pQPbqvP8z21sWN8qZKSo7pxEVs6K22Johp
    const REAL_TX7_BASE64: &str = "As7wE/epjlX1pS0WGiEb91phmEM7qgPThY0WgbgT3iT5DPrG87Gpcxqmz/fZ2xQ4dv6/sFVChYrr0LIh3kGqUA8/pecuQWJ7iKWuqaOBcRyoIKoqA5uJlY+QImK4t2GeSaflDzctcft2c4IvLBlxpag17ZMWazMqz2JBGgd1SmoFgAIBBRDX6YjW56lQwn+O17i7jjcjzC1eF63s8vP6w8CsNV9uBMOAvIYcfaKJKbntsRZhkmE5z6xpVI3UbVOSlAkYpnljNaQ2AtK4l+IcRXn2ydERhF3PwkoQz4S+L5MCsM2x86oxuCXqLN1xkobcvu0DR0NjVwT23SpDeWAtlsgQPSNA20xJ/MUsOgeFJxuPlngjI24BL4ZwBY9KLHI0WwpNSFalXM81j6oYI3MoMZ+9ymq4tQ2Zkay+bd9zCYNxPPQZyryANBhCc5KMkz14UHkwZqhpHsA0BpmGCVHXQKwoAELYbXuLntEEYI0LF0BkR8R+qu33k4W2mmtaihzBna5tNajviPH/o6Lf5he9xONXMlGjIuP8roHlpFc5DmR1HACkZeKg80OHuuYEKqH5J9guy/ZYT5HW7JwaFFRk3GveYoXrV91ZL55tRxnYTx7WNVa7qyePbVB8wqdAssrLg9oEF+/FAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADBkZv5SEXMv/srbpyw5vnvIzlu8X3EmssQ5s6QAAAAAnk1I8BnjipjWjfEIVY5ELgMj6qznalm0dryLHTf7MuBHnVW/IxwG7udMVuzmgVB/2xst6j9I5RArHNola8E48G3fbh12Whk9nL4UbO63msHLSF7V9bN5E6jPWFfv8AqXptQ8QgmAoVIMbdzGNCR+m9pOUpyXDcQ8wSdDENjksvBgwABQIo6AgADAAJAwAAAAAAAAAADgUDACIPCwmT8Xtk9ISudv8ORAAECiMgDw8OHw4kAAASCwQKExQPIw8gEBEmFQsWGBcZBAMADyIPIyUnACgaBAMeGx0PCRwCBg4NAAEDCgUHIiAPDyUhc7tk+swxxK8Um4r3AQAAAAA0K/cBAAAAAAAAAAAAAAMAAAB0AcoPAAOSAgAAAAtGFwAABAAAAAAoBEYXAAJ4ASwAAACBgRVqAAAAAAEAAAAAAAAAgJaYAAAAAAABAAAATQkNAAAAAAAyAAAAAAAAABAnAgMPAwMAAAEJCwIACAwCAAAAEQ8AAAAAAAAEKb+VBypPvwTfcXWT5zi8zCEnKBXCRxqA2fn1VbDUhCUABAAoAhc32dQnS2zFLlchy1ks/hE9pmWD17IjlWmWM7Bf6Ogq+QU+P4+GiwIfOVEeco22aHXe6ued3Jm1CXy2P74xNcI96BRXmWGT5tpVBY6PjZOLApGMeS0YM07Po4EiEOOV4Ah6w0iCKUuQPkq5T3mRQbXSWb0F7bWz7rECsOw=";

    #[test]
    fn test_mid_chain_rfq_after_a_newer_swap_type() {
        let tx = decode_transaction_base64(REAL_TX7_BASE64).unwrap();
        let fill_ix = tx
            .message
            .instructions
            .iter()
            .find(|ix| ix.fill.is_some())
            .expect("should find the embedded RFQ leg after a DynamicV2 step");

        let (fill, analysis) = fill_ix.fill.as_ref().unwrap();

        assert_eq!(fill.taker_side, Side::Ask);
        // Mid-chain leg — input only known at runtime, so we honestly return 0.
        assert_eq!(fill.amount_in_atoms, 0);
        assert_eq!(fill.params.tick_size_qpb, 1);
        assert_eq!(fill.params.lot_size_base, 10_000_000);
        assert_eq!(fill.params.levels.len(), 1);
        assert_eq!(fill.params.levels[0].px_ticks, 854_349);
        assert_eq!(fill.params.levels[0].qty_lots, 50);

        // Zero amounts follow from amount_in=0 — sweep has nothing to consume.
        assert_eq!(analysis.amount_spent_atoms, 0);
        assert_eq!(analysis.amount_out_atoms, 0);
        assert_eq!(analysis.levels_consumed, 0);
        assert_eq!(analysis.total_lots_filled, 0);
    }

    // ---- Rejection tests ----

    const TEST_TAKER: [u8; 32] = [0x01; 32];
    const TEST_MAKER_AUTH: &str = "917Yp1mesMs14d32kDwH4uNocdhuB67QzzaYKezkjy4B";
    const TEST_TOKEN_PROGRAM: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

    fn key32(s: &str) -> [u8; 32] {
        bs58::decode(s).into_vec().unwrap().try_into().unwrap()
    }

    /// Serialize a legacy transaction. Counts and lengths must be < 128.
    fn legacy_tx(header: [u8; 3], keys: &[[u8; 32]], ixs: &[(u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut msg = header.to_vec();
        msg.push(keys.len() as u8);
        keys.iter().for_each(|k| msg.extend_from_slice(k));
        msg.extend_from_slice(&[0u8; 32]); // blockhash
        msg.push(ixs.len() as u8);
        for (program, accounts, data) in ixs {
            msg.push(*program);
            msg.push(accounts.len() as u8);
            msg.extend_from_slice(accounts);
            // compact-u16 data length (data < 16384 bytes)
            if data.len() < 128 {
                msg.push(data.len() as u8);
            } else {
                msg.extend_from_slice(&[(data.len() & 0x7f) as u8 | 0x80, (data.len() >> 7) as u8]);
            }
            msg.extend_from_slice(data);
        }
        let mut tx = vec![header[0]];
        tx.extend(std::iter::repeat_n(0u8, 64 * header[0] as usize));
        tx.extend_from_slice(&msg);
        tx
    }

    #[test]
    fn test_maker_in_second_instruction_is_not_exclusive() {
        // keys: 0 taker, 1 maker auth (signers); 2..=5 writable token accounts;
        // 6 base mint, 7 quote mint, 8 token program, 9 sysvar, 10 RFQ program.
        let keys = [
            TEST_TAKER,
            key32(TEST_MAKER_AUTH),
            [0x11; 32],
            [0x22; 32],
            key32("FmQGEXvc2houbBgw1HVPYf7gA6JBxzhCMUQWK1tky7B9"),
            key32("FUU2uSdMnTVcZWesD5Fen8AJUs7mSMdnM6qKMUCnqVw6"),
            key32("A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"),
            key32("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
            key32(TEST_TOKEN_PROGRAM),
            key32("Sysvar1nstructions1111111111111111111111111"),
            key32(RFQ_V2_PROGRAM_ID),
        ];
        let fill_data = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)]);
        let fill = (10u8, vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9], fill_data);
        let mut transfer_data = vec![3u8];
        transfer_data.extend_from_slice(&1_000_000_000u64.to_le_bytes());
        // SPL transfer: maker base account -> taker, authorized by the maker.
        let drain = (8u8, vec![4, 2, 1], transfer_data);

        let honest = legacy_tx([2, 1, 5], &keys, std::slice::from_ref(&fill));
        let tx = decode_transaction_bytes(&honest).unwrap();
        assert!(tx.message.instructions[0].fill.is_some());
        assert!(check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH).is_exclusive());

        let bad = legacy_tx([2, 1, 5], &keys, &[fill, drain]);
        let tx = decode_transaction_bytes(&bad).unwrap();
        let report = check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH);
        assert_eq!(report.fill_instruction_indices, vec![0]);
        assert_eq!(report.non_fill_instruction_indices, vec![1]);
        assert!(!report.is_exclusive());
    }

    #[test]
    fn test_spoofed_fill_in_token_transfer_is_not_a_fill() {
        // SPL Token Transfer whose data has fill-shaped bytes appended; no RFQ/Jupiter program.
        let mut data = vec![3u8];
        data.extend_from_slice(&1_000_000_000u64.to_le_bytes());
        // Fill-shaped bytes without discriminator, as in the proven exploit.
        data.extend_from_slice(&build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)])[8..]);
        data.extend_from_slice(&[0u8; 8]);
        let keys = [
            TEST_TAKER,
            key32(TEST_MAKER_AUTH),
            key32("FmQGEXvc2houbBgw1HVPYf7gA6JBxzhCMUQWK1tky7B9"),
            [0x22; 32],
            key32(TEST_TOKEN_PROGRAM),
        ];
        let tx = legacy_tx([2, 1, 1], &keys, &[(4, vec![2, 3, 1], data)]);

        let tx = decode_transaction_bytes(&tx).unwrap();
        assert!(tx.message.instructions[0].fill.is_none());
        let report = check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH);
        assert!(!report.is_exclusive(), "{report}");
    }

    #[test]
    fn test_unknown_transaction_versions_are_refused() {
        let keys = [TEST_TAKER, key32(TEST_MAKER_AUTH)];
        let legacy = legacy_tx([2, 1, 0], &keys, &[]);
        let with_version = |at: usize, version: u8| {
            decode_transaction_bytes(&[&legacy[..at], &[version], &legacy[at..]].concat())
        };
        let message_at = 1 + 2 * 64;
        let v0 = with_version(message_at, 0x80).unwrap();
        assert_eq!(v0.message.version, MessageVersion::V0);

        // From version 1 on, the version is in front of the whole transaction.
        for (at, version) in [(0, 0x82), (message_at, 0x81), (message_at, 0xff)] {
            let error = with_version(at, version).unwrap_err().to_string();
            assert!(error.contains("version"), "{error}");
        }
    }

    /// REAL_TX2, compiled as version 1 by the solana-message crate, with a value for every limit.
    const REAL_TX2_V1_BASE64: &str = "gQIBCB8AAABI0gRngNjo/SnDPA3z2XzUD89lQi/NIq+aEwSiroYlxwEOlpqbn6o1WGX58rhcgyGCXxlktpgH48SglEn4D+qHMP925OZXuYs7KeNtt4l2ZxOIK5brFJs10C+Ch1IoaZCGuBUcSuK7MsL46Rq7SF73MJU6iH4VgY7kkimLpn16IMmxzKYWSLVNPABGemoRh2IC5+qc8Z1IcIQ2SWE0dbX3lX3XDN1sPYOMmaxV5QajzizK3Ud8JdMKkPML/GYipWTOIdtjecj/osn4Wsppt6OzLN+qBRRBwfnZU+16g1g0LNZ0BHnVW/IxwG7udMVuzmgVB/2xst6j9I5RArHNola8E48Gp9UXGHvRZjXa1ARV/cLAwSTGjyFWdaXbustfCAAAAAbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpCeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4K8cNDIYjKOmNRNaE6GJUazr0p5qwu7Tj5Hm3Rsjs8V4ZWiomhcdC/c2uqcDy53gWmTl7EOTkZK8F8/G7bcHN7tD/6J/XX9kp0wJsfKVh53ksJqzbfyd1RSzIap7OM5ejG+nrzvtutOj1l82qryXQxsbvkwtL24OR8pgIDRS9dYYgTAAAAAAAAwFwVAAAAAAQAAAQABhdYAAACAwsNCAgGDAYJAAECAwUECw0ICAcKu2T6zDHErxQACT0AAAAAANg0DAAAAAAAMgAAAAAAAQAAAHgBLAAAAJVunWkAAAAAAQAAAAAAAABAQg8AAAAAAAEAAAA2DQMAAAAAAOgDAAAAAAAAECcAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn test_version_1_tells_the_same_as_version_0() {
        let mut v0 = decode_transaction_base64(REAL_TX2_BASE64).unwrap().message;
        let mut table = vec![String::new(); 41];
        table[0] = "D8cy77BBepLMngZx6ZukaTff5hCt1HrWyKk3Hnd9oitf".to_string();
        table[2] = "jitodontfront1111111111111111JustUseJupiter".to_string();
        table[20] = TEST_TOKEN_PROGRAM.to_string();
        table[40] = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string();
        let table_key = v0.address_table_lookups[0].account_key.clone();
        resolve_address_lookups(&mut v0, &LookupTableMap::from([(table_key, table)]));

        let v1 = decode_transaction_base64(REAL_TX2_V1_BASE64)
            .unwrap()
            .message;
        assert_eq!(v1.version, MessageVersion::V1);
        assert_eq!(v1.recent_blockhash, v0.recent_blockhash);
        assert!(check_fill_exclusivity(&v1, TEST_MAKER_AUTH).is_exclusive());

        let [v0, v1] = [v0, v1].map(|message| {
            let mut instructions = message.instructions.into_iter();
            let ix = instructions.find(|ix| ix.fill.is_some()).unwrap();
            let accounts = ix.accounts.into_iter();
            let accounts = accounts.map(|a| (a.pubkey, a.is_signer, a.is_writable, a.label));
            (ix.data, ix.fill_mints, accounts.collect::<Vec<_>>())
        });
        assert_eq!(v1, v0);
    }

    /// Serialize a version 1 transaction that sets only the compute unit limit.
    fn v1_tx(header: [u8; 3], keys: &[[u8; 32]], ixs: &[(u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut tx = vec![0x81];
        tx.extend_from_slice(&header);
        tx.extend_from_slice(&0b100u32.to_le_bytes());
        tx.extend_from_slice(&[0u8; 32]); // blockhash
        tx.extend_from_slice(&[ixs.len() as u8, keys.len() as u8]);
        keys.iter().for_each(|k| tx.extend_from_slice(k));
        tx.extend_from_slice(&1_400_000u32.to_le_bytes());
        for (program, accounts, data) in ixs {
            tx.extend_from_slice(&[*program, accounts.len() as u8]);
            tx.extend_from_slice(&(data.len() as u16).to_le_bytes());
        }
        for (_, accounts, data) in ixs {
            tx.extend_from_slice(accounts);
            tx.extend_from_slice(data);
        }
        for signer in 1..=header[0] {
            tx.extend_from_slice(&[signer; 64]);
        }
        tx
    }

    #[test]
    fn test_version_1_with_several_instructions_and_signatures() {
        let route = route_v2_data(&[rfq_route_step()], &[]);
        let ixs = [
            (8, vec![], vec![]),
            (11, rfq_block_accounts(), route),
            (8, vec![4, 2, 1], vec![3; 9]),
        ];
        let v1 = v1_tx([2, 1, 6], &jupiter_keys(), &ixs);
        let v1 = decode_transaction_bytes(&v1).unwrap();
        let signatures = [[1; 64], [2; 64]].map(|s| bs58::encode(s).into_string());
        assert_eq!(v1.signatures, signatures);

        let legacy = legacy_tx([2, 1, 6], &jupiter_keys(), &ixs);
        let legacy = decode_transaction_bytes(&legacy).unwrap().message;
        let text =
            |message: &DecodedMessage| message.to_string().split_once('\n').unwrap().1.to_string();
        assert_eq!(text(&v1.message), text(&legacy)); // all but the version

        let report = check_fill_exclusivity(&v1.message, TEST_MAKER_AUTH);
        assert_eq!(report.fill_instruction_indices, vec![1]);
        assert_eq!(report.non_fill_instruction_indices, vec![2]);
    }

    #[test]
    fn test_broken_version_1_transactions_are_refused() {
        let with = |program: u8, accounts: Vec<u8>| {
            let route = route_v2_data(&[rfq_route_step()], &[]);
            v1_tx([2, 1, 6], &jupiter_keys(), &[(program, accounts, route)])
        };
        let good = with(11, rfq_block_accounts());
        assert!(decode_transaction_bytes(&good).is_ok());
        for len in 0..good.len() {
            assert!(decode_transaction_bytes(&good[..len]).is_err(), "{len}");
        }

        // An unknown limit, and each half of the priority fee
        for config in [0b100100, 0b101, 0b110] {
            let mut tx = good.clone();
            tx[4] = config;
            let error = decode_transaction_bytes(&tx).unwrap_err().to_string();
            assert!(error.contains("config"), "{error}");
        }

        // Code without version 1 support could read another message out of these
        let mut unsigned = good.clone();
        unsigned[1] = 0;
        let mut large = good.clone();
        large.resize(4096, 0);
        assert!(decode_transaction_bytes(&large).is_ok());
        large.push(0);
        for tx in [unsigned, large] {
            let error = decode_transaction_bytes(&tx).unwrap_err().to_string();
            assert!(error.contains("too large or has no signer"), "{error}");
        }

        // There is no lookup table where key 12 could come from
        let mut accounts = rfq_block_accounts();
        accounts[11] = 12;
        for tx in [with(12, rfq_block_accounts()), with(11, accounts)] {
            let error = decode_transaction_bytes(&tx).unwrap_err().to_string();
            assert!(error.contains("index"), "{error}");
        }
    }

    #[test]
    fn test_two_fill_instructions_are_not_exclusive() {
        let report = ExclusivityReport {
            pubkey: TEST_MAKER_AUTH.to_string(),
            fill_instruction_indices: vec![0, 1],
            non_fill_instruction_indices: vec![],
            has_unresolved_accounts: false,
        };
        assert!(!report.is_exclusive());
    }

    #[test]
    fn test_analyze_fill_total_out_overflow_is_error() {
        let levels = [(1u64, 1_000_000_000_000u64); 20];
        let data = build_instruction_data(Side::Bid, 20_000_000_000_000, 0, 1, 1_000_000, &levels);
        let ix = decode_fill_instruction(&data).unwrap();
        assert!(analyze_fill(&ix).is_err());
    }

    // ---- Jupiter instruction exclusivity / fill-detection tests ----

    const TEST_JUPITER_ACCOUNT_COUNT: usize = 12;

    /// Keys: 0 taker, 1 maker auth (signers); 2..=5 writable token accounts;
    /// 6 base mint, 7 quote mint, 8 token program, 9 sysvar, 10 RFQ, 11 Jupiter.
    fn jupiter_keys() -> [[u8; 32]; TEST_JUPITER_ACCOUNT_COUNT] {
        [
            TEST_TAKER,
            key32(TEST_MAKER_AUTH),
            [0x11; 32],
            [0x22; 32],
            key32("FmQGEXvc2houbBgw1HVPYf7gA6JBxzhCMUQWK1tky7B9"),
            key32("FUU2uSdMnTVcZWesD5Fen8AJUs7mSMdnM6qKMUCnqVw6"),
            key32("A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"),
            key32("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
            key32(TEST_TOKEN_PROGRAM),
            key32("Sysvar1nstructions1111111111111111111111111"),
            key32(RFQ_V2_PROGRAM_ID),
            key32(JUPITER_PROGRAM_ID),
        ]
    }

    /// `JupiterRfqV2` step (swap tag 120) carrying `fill_data`.
    fn rfq_route_step_with(fill_data: &[u8]) -> Vec<u8> {
        let mut step = vec![120u8, 0];
        step.extend_from_slice(&(fill_data.len() as u32).to_le_bytes());
        step.extend_from_slice(fill_data);
        step.extend_from_slice(&[0x10, 0x27, 0, 1]); // bps = 10_000, input 0, output 1
        step
    }

    /// A step as the chain reads it: only the params, without discriminator, side and amount.
    fn rfq_route_step() -> Vec<u8> {
        rfq_route_step_with(&build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)])[17..])
    }

    /// Non-RFQ step: `Saber` (tag 0).
    fn saber_route_step() -> Vec<u8> {
        vec![0u8, 0x10, 0x27, 0, 1]
    }

    /// route_v2 data: disc | in | quoted | slippage | fee | pos_slippage | plan.
    fn route_v2_data(steps: &[Vec<u8>], trailing: &[u8]) -> Vec<u8> {
        let mut d = vec![187u8, 100, 250, 204, 49, 196, 175, 20];
        d.extend_from_slice(&100u64.to_le_bytes());
        d.extend_from_slice(&1u64.to_le_bytes());
        d.extend_from_slice(&[0u8; 6]);
        d.extend_from_slice(&(steps.len() as u32).to_le_bytes());
        steps.iter().for_each(|s| d.extend_from_slice(s));
        d.extend_from_slice(trailing);
        d
    }

    /// The same steps in the older `route` layout: disc | plan | in | quoted | slippage | fee.
    fn route_v1_data(steps: &[Vec<u8>]) -> Vec<u8> {
        let mut d = vec![229u8, 23, 203, 151, 122, 227, 173, 42];
        d.extend_from_slice(&(steps.len() as u32).to_le_bytes());
        for step in steps {
            let (swap, tail) = step.split_at(step.len() - 4); // tail: bps (2 bytes), input, output
            d.extend_from_slice(swap);
            d.extend_from_slice(&[100, tail[2], tail[3]]); // one percent byte instead of the bps
        }
        d.extend_from_slice(&100u64.to_le_bytes());
        d.extend_from_slice(&[0u8; 11]);
        d
    }

    fn decode_jupiter_tx(accounts: Vec<u8>, data: Vec<u8>) -> DecodedTransaction {
        let tx = legacy_tx([2, 1, 6], &jupiter_keys(), &[(11, accounts, data)]);
        decode_transaction_bytes(&tx).unwrap()
    }

    /// RFQ program marker followed by the 11 fill_exact_in accounts.
    fn rfq_block_accounts() -> Vec<u8> {
        vec![10, 0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9]
    }

    #[test]
    fn test_jupiter_single_rfq_step_is_exclusive() {
        let tx = decode_jupiter_tx(
            rfq_block_accounts(),
            route_v2_data(&[rfq_route_step()], &[]),
        );
        assert!(tx.message.instructions[0].fill.is_some());
        assert!(check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH).is_exclusive());
    }

    #[test]
    fn test_fill_for_an_account_of_jupiter_itself() {
        // In shared-accounts routes the taker is an account of Jupiter's program, so its
        // signature is not in the transaction.
        let mut keys = jupiter_keys().to_vec();
        keys.push([0x44; 32]);
        let mut accounts = rfq_block_accounts();
        accounts[1] = 12;
        let shared_accounts_route_v2 = [209, 152, 83, 147, 124, 254, 216, 233, 1];
        let route_v2 = route_v2_data(&[rfq_route_step()], &[]);
        let data = [&shared_accounts_route_v2[..], &route_v2[8..]].concat();

        let tx = legacy_tx([2, 1, 7], &keys, &[(11, accounts, data)]);
        let tx = decode_transaction_bytes(&tx).unwrap();
        assert!(tx.message.instructions[0].fill.is_some());
        assert!(check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH).is_exclusive());
    }

    #[test]
    fn test_only_the_layout_that_the_chain_reads_is_accepted() {
        // Side and amount in front of the params, with and without the discriminator.
        let wrong = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)]);
        for fill_data in [&wrong[..], &wrong[8..]] {
            let data = route_v2_data(&[rfq_route_step_with(fill_data)], &[]);
            assert!(decode_jupiter_rfq_fill(&data).is_none());
        }
    }

    #[test]
    fn test_size_is_unknown_when_the_amount_of_the_route_does_not_tell_it() {
        let pool = |input: u8, output: u8| vec![0u8, 0x10, 0x27, input, output];
        for route_data in [|steps: &[Vec<u8>]| route_v2_data(steps, &[]), route_v1_data] {
            let lots = |steps: &[Vec<u8>]| {
                let (_, analysis) = decode_jupiter_rfq_fill(&route_data(steps)).unwrap();
                analysis.total_lots_filled
            };
            assert_eq!(lots(&[rfq_route_step()]), 100);
            assert_eq!(lots(&[rfq_route_step(), pool(1, 2)]), 100);
            // The pool adds to token 0, so the RFQ step takes in more than the amount of the route
            assert_eq!(lots(&[pool(1, 0), rfq_route_step()]), 0);
            // The RFQ step takes in token 1, and the amount of the route is one of token 0
            let mut later_step = rfq_route_step();
            let tokens = later_step.len() - 2;
            later_step[tokens..].copy_from_slice(&[1, 2]);
            assert_eq!(lots(&[later_step]), 0);
        }
    }

    #[test]
    fn test_part_that_completes_a_split_gets_what_is_left() {
        let part = |step: Vec<u8>, bps: u16| {
            [&step[..step.len() - 4], &bps.to_le_bytes(), &[0, 1]].concat()
        };
        for (steps, lots) in [
            // The pool gets 33 of the 100 atoms, so 67 are left for the RFQ.
            (
                [part(saber_route_step(), 3333), part(rfq_route_step(), 6667)],
                67,
            ),
            // Every other part is rounded down, here from 66.67 and 66.66.
            (
                [part(rfq_route_step(), 6667), part(saber_route_step(), 3333)],
                66,
            ),
            (
                [part(saber_route_step(), 3333), part(rfq_route_step(), 6666)],
                66,
            ),
        ] {
            let (_, analysis) = decode_jupiter_rfq_fill(&route_v2_data(&steps, &[])).unwrap();
            assert_eq!(analysis.total_lots_filled, lots);
        }
    }

    #[test]
    fn test_amount_that_buys_no_lot_is_not_a_fill() {
        // One lot costs 101 atoms and the route brings 100.
        let fill_data = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(101, 1)]);
        let data = route_v2_data(&[rfq_route_step_with(&fill_data[17..])], &[]);
        assert!(decode_jupiter_rfq_fill(&data).is_none());
    }

    #[test]
    fn test_a_route_may_list_many_levels() {
        let fill_data = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 1); 50]);
        let data = route_v2_data(&[rfq_route_step_with(&fill_data[17..])], &[]);
        let (_, analysis) = decode_jupiter_rfq_fill(&data).unwrap();
        assert_eq!(analysis.total_lots_filled, 50);
    }

    #[test]
    fn test_only_exact_in_routes_tell_the_size() {
        let v1 = route_v1_data(&[rfq_route_step()]);
        let v2 = route_v2_data(&[rfq_route_step()], &[]);
        // `*_with_token_ledger` leaves out the amount, 8 of the last 19 bytes.
        let ledger = [&v1[..v1.len() - 19], &[0; 11]].concat();
        // Every `shared_accounts_*` instruction has an id behind its discriminator.
        // `*_with_attestation` has 74 more bytes at the end.
        let attested = [&v2[..], &[0xff; 74]].concat();
        for (start, route, lots) in [
            (&[193, 32, 155, 51, 65, 214, 156, 129, 1][..], &v1, 100), // shared_accounts_route
            (&[209, 152, 83, 147, 124, 254, 216, 233, 1], &v2, 100),   // shared_accounts_route_v2
            (&[160, 117, 44, 52, 220, 77, 81, 64], &attested, 100),    // route_with_attestation
            (&[37, 46, 249, 126, 201, 162, 56, 202, 1], &attested, 100), // shared_accounts_route_with_..
            (&[208, 51, 239, 151, 123, 43, 237, 92], &v1, 0),            // exact_out_route
            (&[176, 209, 105, 168, 154, 125, 69, 62, 1], &v1, 0), // shared_accounts_exact_out_route
            (&[157, 138, 184, 82, 21, 244, 243, 36], &v2, 0),     // exact_out_route_v2
            (&[53, 96, 229, 202, 216, 187, 250, 24, 1], &v2, 0), // shared_accounts_exact_out_route_v2
            (&[150, 86, 71, 116, 167, 93, 14, 104], &ledger, 0), // route_with_token_ledger
            (&[230, 121, 143, 80, 119, 159, 106, 170, 1], &ledger, 0), // shared_accounts_route_with_..
        ] {
            let data = [start, &route[8..]].concat();
            let (_, analysis) = decode_jupiter_rfq_fill(&data).unwrap();
            assert_eq!(analysis.total_lots_filled, lots, "{start:?}");
        }
    }

    #[test]
    fn test_fill_from_any_other_program_is_not_a_fill() {
        let mut keys = jupiter_keys();
        keys[11] = [0x33; 32]; // neither Jupiter nor the RFQ program
        let direct = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)]);
        for (accounts, data) in [
            (
                rfq_block_accounts(),
                route_v2_data(&[rfq_route_step()], &[]),
            ),
            (rfq_block_accounts()[1..].to_vec(), direct),
        ] {
            let tx = legacy_tx([2, 1, 6], &keys, &[(11, accounts, data)]);
            let tx = decode_transaction_bytes(&tx).unwrap();
            assert!(tx.message.instructions[0].fill.is_none());
        }
    }

    #[test]
    fn test_maker_reused_in_other_leg_of_same_jupiter_instruction_is_not_exclusive() {
        let mut accounts = rfq_block_accounts();
        accounts.push(1); // maker also listed again, as a DEX-leg authority
        let steps = [rfq_route_step(), saber_route_step()];
        let tx = decode_jupiter_tx(accounts, route_v2_data(&steps, &[]));
        assert!(tx.message.instructions[0].fill.is_some());
        let report = check_fill_exclusivity(&tx.message, TEST_MAKER_AUTH);
        assert!(!report.is_exclusive(), "{report}");
        assert_eq!(report.non_fill_instruction_indices, vec![0]);
    }

    #[test]
    fn test_jupiter_route_with_two_rfq_steps_has_no_fill() {
        let steps = [rfq_route_step(), rfq_route_step()];
        let tx = decode_jupiter_tx(rfq_block_accounts(), route_v2_data(&steps, &[]));
        assert!(tx.message.instructions[0].fill.is_none());
    }

    #[test]
    fn test_jupiter_route_without_rfq_step_ignores_appended_fill_bytes() {
        let decoy = rfq_route_step();
        let tx = decode_jupiter_tx(
            rfq_block_accounts(),
            route_v2_data(&[saber_route_step()], &decoy),
        );
        assert!(tx.message.instructions[0].fill.is_none());
    }

    #[test]
    fn test_jupiter_instruction_with_rfq_program_listed_twice_has_no_fill() {
        let mut accounts = rfq_block_accounts();
        accounts.push(10);
        let tx = decode_jupiter_tx(accounts, route_v2_data(&[rfq_route_step()], &[]));
        assert!(tx.message.instructions[0].fill.is_none());
    }

    #[test]
    fn test_mints_and_accounts_behind_lookup_tables() {
        // 12 keys, then the writable entries of both tables (12, 13), then the readonly ones (14, 15)
        let accounts = vec![10, 0, 1, 2, 3, 4, 13, 6, 15, 8, 8, 9];
        let data = route_v2_data(&[rfq_route_step()], &[0; 128]);
        let mut tx = legacy_tx([2, 1, 6], &jupiter_keys(), &[(11, accounts, data)]);
        tx.insert(1 + 2 * 64, 0x80); // version 0

        // 2 tables, each with its key, one writable entry and one readonly entry. The first table
        // has no entry 9, and that must not move the accounts behind it.
        tx.extend([&[2][..], &[7; 32], &[1, 9, 1, 9], &[8; 32], &[1, 1, 1, 0]].concat());
        let mut message = decode_transaction_bytes(&tx).unwrap().message;

        let tables = [
            ([7; 32], ["a", "b"]),
            ([8; 32], ["our mint", "our account"]),
        ];
        let tables = tables.map(|(key, entries)| {
            (
                bs58::encode(key).into_string(),
                entries.map(String::from).to_vec(),
            )
        });
        resolve_address_lookups(&mut message, &tables.into());
        let instruction = &message.instructions[0];
        assert_eq!(instruction.accounts[6].pubkey, "our account");
        assert_eq!(
            instruction.fill_mints.as_ref().unwrap().quote_mint,
            "our mint"
        );
    }

    #[test]
    fn test_the_fill_is_the_block_behind_the_rfq_program() {
        // The same accounts behind another program, with swapped mints
        let mut accounts = vec![8, 0, 1, 2, 3, 4, 5, 7, 6, 8, 8, 9];
        accounts.extend(rfq_block_accounts());
        let tx = decode_jupiter_tx(accounts, route_v2_data(&[rfq_route_step()], &[]));
        let instruction = &tx.message.instructions[0];
        assert_eq!(instruction.accounts[13].label.as_deref(), Some("user"));
        let quote_mint = &instruction.fill_mints.as_ref().unwrap().quote_mint;
        assert_eq!(quote_mint, &tx.message.account_keys[7]);
    }

    /// Serialize a v0 transaction with address table lookups. Counts and lengths must be < 128.
    fn v0_tx(
        header: [u8; 3],
        keys: &[[u8; 32]],
        ixs: &[(u8, Vec<u8>, Vec<u8>)],
        lookups: &[([u8; 32], &[u8], &[u8])],
    ) -> Vec<u8> {
        let mut tx = legacy_tx(header, keys, ixs);
        tx.insert(1 + 64 * header[0] as usize, 0x80);
        tx.push(lookups.len() as u8);
        for (table_key, writable, readonly) in lookups {
            tx.extend_from_slice(table_key);
            tx.push(writable.len() as u8);
            tx.extend_from_slice(writable);
            tx.push(readonly.len() as u8);
            tx.extend_from_slice(readonly);
        }
        tx
    }

    fn lookup_table_map(entries: &[([u8; 32], &[&str])]) -> LookupTableMap {
        entries
            .iter()
            .map(|(key, addrs)| {
                (
                    bs58::encode(key).into_string(),
                    addrs.iter().map(|s| (*s).to_string()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn test_embedded_fill_with_rfq_program_behind_lookup_table() {
        // Static keys omit RFQ_V2_PROGRAM_ID, quote_mint (USDC), and instructions_sysvar:
        // 0 taker, 1 maker auth (signers); 2..=5 writable token accounts;
        // 6 base mint, 7 token program, 8 Jupiter.
        let keys = [
            TEST_TAKER,
            key32(TEST_MAKER_AUTH),
            [0x11; 32],
            [0x22; 32],
            key32("FmQGEXvc2houbBgw1HVPYf7gA6JBxzhCMUQWK1tky7B9"),
            key32("FUU2uSdMnTVcZWesD5Fen8AJUs7mSMdnM6qKMUCnqVw6"),
            key32("A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"),
            key32(TEST_TOKEN_PROGRAM),
            key32(JUPITER_PROGRAM_ID),
        ];
        // Readonly lookup indices: 9 = RFQ program, 10 = USDC quote mint, 11 = instructions sysvar.
        let accounts = vec![9, 0, 1, 2, 3, 4, 5, 6, 10, 7, 7, 11];
        let table_key = [0xAA; 32];
        let tx = v0_tx(
            [2, 1, 3],
            &keys,
            &[(8, accounts, route_v2_data(&[rfq_route_step()], &[]))],
            &[(table_key, &[], &[0, 1, 2])],
        );

        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        // Fails closed before lookup tables are resolved.
        assert!(message.instructions[0].fill.is_none());
        assert!(message.instructions[0].fill_mints.is_none());
        assert!(message.instructions[0]
            .accounts
            .iter()
            .all(|a| a.label.is_none()));
        assert!(!check_fill_exclusivity(&message, TEST_MAKER_AUTH).is_exclusive());

        let usdc = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let tables = lookup_table_map(&[(
            table_key,
            &[
                RFQ_V2_PROGRAM_ID,
                usdc,
                "Sysvar1nstructions1111111111111111111111111",
            ],
        )]);
        resolve_address_lookups(&mut message, &tables);

        let ix = &message.instructions[0];
        let (fill, analysis) = ix
            .fill
            .as_ref()
            .expect("embedded fill decoded after ALT resolution");
        assert_eq!(fill.taker_side, Side::Bid);
        assert_eq!(analysis.total_lots_filled, 100);

        let mints = ix.fill_mints.as_ref().expect("fill_mints populated");
        assert_eq!(
            mints.base_mint,
            "A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp"
        );
        assert_eq!(mints.quote_mint, usdc);
        assert_eq!(mints.input_mint, usdc);
        assert_eq!(mints.output_mint, mints.base_mint);

        let labels: Vec<Option<&str>> = ix.accounts.iter().map(|a| a.label.as_deref()).collect();
        let mut expected_labels = vec![None];
        expected_labels.extend(FILL_ACCOUNT_LABELS.iter().copied().map(Some));
        assert_eq!(labels, expected_labels);

        assert!(check_fill_exclusivity(&message, TEST_MAKER_AUTH).is_exclusive());
    }

    #[test]
    fn test_direct_fill_with_quote_mint_behind_lookup_table() {
        let mut accounts = rfq_block_accounts()[1..].to_vec();
        accounts[7] = 12; // LookupReadonly[0]
        let data = build_instruction_data(Side::Bid, 100, 0, 1, 1, &[(1, 100)]);
        let table_key = [0xFF; 32];
        let tx = v0_tx(
            [2, 1, 6],
            &jupiter_keys(),
            &[(10, accounts, data)],
            &[(table_key, &[], &[0])],
        );
        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        let tables = lookup_table_map(&[(table_key, &["our mint"])]);
        resolve_address_lookups(&mut message, &tables);

        let mints = message.instructions[0].fill_mints.as_ref().unwrap();
        assert_eq!(mints.quote_mint, "our mint");
        assert_eq!(mints.input_mint, "our mint"); // the taker buys base
    }

    #[test]
    fn test_decoy_block_behind_lookup_program_is_ignored() {
        // Static keys omit RFQ_V2_PROGRAM_ID: 0 taker, 1 maker auth, 2..=5 writable,
        // 6 base mint, 7 quote mint, 8 token program, 9 sysvar, 10 Jupiter.
        let mut keys = jupiter_keys().to_vec();
        keys.remove(10); // remove static RFQ_V2_PROGRAM_ID; Jupiter is now index 10
                         // Readonly lookup indices: 11 = unrelated AMM program, 12 = RFQ_V2_PROGRAM_ID.
        let mut accounts = vec![11, 0, 1, 2, 3, 4, 5, 7, 6, 8, 8, 9]; // decoy with swapped mints
        accounts.extend([12, 0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9]); // real block
        let table_key = [0xBB; 32];
        let tx = v0_tx(
            [2, 1, 5],
            &keys,
            &[(10, accounts, route_v2_data(&[rfq_route_step()], &[]))],
            &[(table_key, &[], &[0, 1])],
        );

        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        assert!(message.instructions[0].fill.is_none());

        let tables = lookup_table_map(&[(
            table_key,
            &[
                "6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P",
                RFQ_V2_PROGRAM_ID,
            ],
        )]);
        resolve_address_lookups(&mut message, &tables);

        let ix = &message.instructions[0];
        assert!(ix.fill.is_some());
        assert!(ix.accounts[..12].iter().all(|a| a.label.is_none()));
        assert_eq!(ix.accounts[13].label.as_deref(), Some("user"));
        assert_eq!(
            ix.fill_mints.as_ref().unwrap().quote_mint,
            message.account_keys[7]
        );
    }

    #[test]
    fn test_second_rfq_program_behind_lookup_table_rejects_fill() {
        // One static RFQ_V2_PROGRAM_ID plus a second one hidden in a lookup table.
        let mut accounts = rfq_block_accounts();
        accounts.push(12); // LookupReadonly[0]
        let table_key = [0xCC; 32];
        let tx = v0_tx(
            [2, 1, 6],
            &jupiter_keys(),
            &[(11, accounts, route_v2_data(&[rfq_route_step()], &[]))],
            &[(table_key, &[], &[0])],
        );

        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        assert!(message.instructions[0].fill.is_some());
        assert!(!check_fill_exclusivity(&message, TEST_MAKER_AUTH).is_exclusive());

        let tables = lookup_table_map(&[(table_key, &[RFQ_V2_PROGRAM_ID])]);
        resolve_address_lookups(&mut message, &tables);

        let ix = &message.instructions[0];
        assert!(ix.fill.is_none());
        assert!(ix.fill_mints.is_none());
        assert!(ix.accounts.iter().all(|a| a.label.is_none()));
    }

    #[test]
    fn test_non_sysvar_behind_lookup_table_rejects_fill() {
        // Static RFQ_V2_PROGRAM_ID, but instructions_sysvar position comes from an ALT
        // and resolves to an unrelated account.
        let mut accounts = rfq_block_accounts();
        accounts[11] = 12; // LookupReadonly[0] instead of static sysvar
        let table_key = [0xDD; 32];
        let tx = v0_tx(
            [2, 1, 6],
            &jupiter_keys(),
            &[(11, accounts, route_v2_data(&[rfq_route_step()], &[]))],
            &[(table_key, &[], &[0])],
        );

        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        assert!(message.instructions[0].fill.is_some());

        let tables = lookup_table_map(&[(table_key, &["11111111111111111111111111111111"])]);
        resolve_address_lookups(&mut message, &tables);

        let ix = &message.instructions[0];
        assert!(ix.fill.is_none());
        assert!(ix.fill_mints.is_none());
        assert!(ix.accounts.iter().all(|a| a.label.is_none()));
    }

    #[test]
    fn test_embedded_fill_partial_lookup_resolution() {
        // RFQ_V2_PROGRAM_ID lives in table A; quote_mint and instructions_sysvar live in table B.
        let mut keys = jupiter_keys().to_vec();
        keys.remove(10); // remove static RFQ_V2_PROGRAM_ID; Jupiter is index 10
                         // Readonly lookup indices: 11 = table A[0] (RFQ), 12 = table B[0] (USDC), 13 = table B[1] (sysvar).
        let accounts = vec![11, 0, 1, 2, 3, 4, 5, 6, 12, 8, 8, 13];
        let table_a = [0xE1; 32];
        let table_b = [0xE2; 32];
        let tx = v0_tx(
            [2, 1, 5],
            &keys,
            &[(10, accounts, route_v2_data(&[rfq_route_step()], &[]))],
            &[(table_a, &[], &[0]), (table_b, &[], &[0, 1])],
        );

        let mut message = decode_transaction_bytes(&tx).unwrap().message;
        assert!(message.instructions[0].fill.is_none());

        // Step 1: resolve only table A — fill is found, quote_mint stays a placeholder.
        resolve_address_lookups(
            &mut message,
            &lookup_table_map(&[(table_a, &[RFQ_V2_PROGRAM_ID])]),
        );
        let ix = &message.instructions[0];
        assert!(ix.fill.is_some());
        assert_eq!(
            ix.fill_mints.as_ref().unwrap().quote_mint,
            "LookupReadonly[1]"
        );

        // Step 2: resolve table B — quote_mint resolves to real pubkey and fill remains valid.
        let usdc = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        resolve_address_lookups(
            &mut message,
            &lookup_table_map(&[(
                table_b,
                &[usdc, "Sysvar1nstructions1111111111111111111111111"],
            )]),
        );
        let ix = &message.instructions[0];
        assert!(ix.fill.is_some());
        assert_eq!(ix.fill_mints.as_ref().unwrap().quote_mint, usdc);
        assert!(check_fill_exclusivity(&message, TEST_MAKER_AUTH).is_exclusive());
    }

    /// A type that is missing in `enum Swap` or `enum CandidateSwap`, or has other fields there
    /// than in the published interface, hides the fill behind it.
    #[cfg(feature = "cli")] // for serde_json
    #[test]
    fn test_every_published_swap_type_is_read() {
        use serde_json::Value;

        fn find<'a>(idl: &'a Value, name: &Value) -> &'a Value {
            let mut types = idl["types"].as_array().unwrap().iter();
            &types.find(|ty| ty["name"] == *name).unwrap()["type"]
        }
        /// Bytes of these fields when every number is zero and every list is empty
        fn size_of_fields(idl: &Value, parent: &Value) -> usize {
            let fields = parent["fields"].as_array().into_iter().flatten();
            fields.map(|field| size(idl, &field["type"])).sum()
        }
        fn size(idl: &Value, ty: &Value) -> usize {
            match ty.as_str() {
                Some("bool" | "u8") => 1,
                Some("u16") => 2,
                Some("u32" | "bytes") => 4,
                Some("u64") => 8,
                Some("u128") => 16,
                Some(other) => panic!("unknown type {other}"),
                None if ty["option"] != Value::Null => 1,
                None if ty["vec"] != Value::Null => 4,
                None if ty["array"] != Value::Null => {
                    ty["array"][1].as_u64().unwrap() as usize * size(idl, &ty["array"][0])
                }
                None => {
                    let ty = find(idl, &ty["defined"]["name"]);
                    match ty["variants"].get(0) {
                        Some(first) => 1 + size_of_fields(idl, first),
                        None => size_of_fields(idl, ty),
                    }
                }
            }
        }

        let idl: Value = serde_json::from_str(include_str!("../idls/aggregator.json")).unwrap();
        let variants = |name: &str| find(&idl, &name.into())["variants"].as_array().unwrap();
        // DynamicV1: a list with one candidate, and no best position
        let mut swaps = variants("Swap").iter();
        let dynamic = swaps.position(|v| v["name"] == "DynamicV1").unwrap() as u8;
        let candidate = (&[dynamic, 1, 0, 0, 0][..], &[0][..]);
        for (name, (start, end)) in [("Swap", Default::default()), ("CandidateSwap", candidate)] {
            for (tag, variant) in variants(name).iter().enumerate() {
                let fields = vec![0; size_of_fields(&idl, variant)];
                let step = [start, &[tag as u8], &fields, end, &[0x10, 0x27, 0, 1]].concat();
                let route = route_v2_data(&[step, rfq_route_step()], &[]);
                // Two RFQ steps in one route are no fill
                let expected = variant["name"] != "JupiterRfqV2";
                let found = decode_jupiter_rfq_fill(&route).is_some();
                assert_eq!(found, expected, "{name}: {variant}");
            }
        }
    }
}
