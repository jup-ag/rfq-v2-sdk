//! Jupiter aggregator instruction decoding.

use borsh::BorshDeserialize;

use crate::analysis::analyze_fill;
use crate::types::{FillAnalysis, FillExactInInstruction, FillExactInParams, Side};

pub const JUPITER_PROGRAM_ID: &str = "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4";

const ROUTE: [u8; 8] = [229, 23, 203, 151, 122, 227, 173, 42];
const ROUTE_WITH_TOKEN_LEDGER: [u8; 8] = [150, 86, 71, 116, 167, 93, 14, 104];
const EXACT_OUT_ROUTE: [u8; 8] = [208, 51, 239, 151, 123, 43, 237, 92];
const SHARED_ACCOUNTS_ROUTE: [u8; 8] = [193, 32, 155, 51, 65, 214, 156, 129];
const SHARED_ACCOUNTS_EXACT_OUT_ROUTE: [u8; 8] = [176, 209, 105, 168, 154, 125, 69, 62];
const SHARED_ACCOUNTS_ROUTE_WITH_TOKEN_LEDGER: [u8; 8] = [230, 121, 143, 80, 119, 159, 106, 170];
const ROUTE_V2: [u8; 8] = [187, 100, 250, 204, 49, 196, 175, 20];
const EXACT_OUT_ROUTE_V2: [u8; 8] = [157, 138, 184, 82, 21, 244, 243, 36];
const SHARED_ACCOUNTS_ROUTE_V2: [u8; 8] = [209, 152, 83, 147, 124, 254, 216, 233];
const SHARED_ACCOUNTS_EXACT_OUT_ROUTE_V2: [u8; 8] = [53, 96, 229, 202, 216, 187, 250, 24];

// Lenient: ignores trailing bytes. `borsh::from_slice` errors on them, but
// Jupiter routes append a `RemainingAccountsInfo` after the args.
fn deser<T: BorshDeserialize>(bytes: &[u8]) -> Option<T> {
    let mut slice = bytes;
    T::deserialize(&mut slice).ok()
}

#[derive(Debug, Clone, BorshDeserialize)]
#[allow(dead_code)]
struct RemainingAccountsSlice {
    accounts_type: u8,
    length: u8,
}

#[derive(Debug, Clone, BorshDeserialize)]
#[allow(dead_code)]
struct RemainingAccountsInfo {
    slices: Vec<RemainingAccountsSlice>,
}

#[derive(Debug, Clone, BorshDeserialize)]
enum JupSide {
    Bid,
    Ask,
}

#[derive(Debug, Clone, BorshDeserialize)]
#[allow(dead_code)]
enum CandidateSwap {
    HumidiFi {
        swap_id: u64,
        is_base_to_quote: bool,
    },
    TesseraV {
        side: JupSide,
    },
    HumidiFiV2 {
        swap_id: u64,
        is_base_to_quote: bool,
    },
    RaydiumV2,   // 3
    RaydiumClmm, // 4
    Whirlpool {
        a_to_b: bool,
    }, // 5
    ZeroFi,      // 6
    BisonFiV2 {
        a_to_b: bool,
    }, // 7
    GoonFiV2 {
        is_bid: bool,
    }, // 8
    GoonFiV3 {
        is_bid: bool,
    }, // 9
    WhirlpoolV2 {
        a_to_b: bool,
        remaining_accounts_info: Option<RemainingAccountsInfo>,
    }, // 10
    ZeroFiSwapV2, // 11
    BisonFiMarketBacked {
        a_to_b: bool,
    }, // 12
    RaydiumClmmV2, // 13
    TesseraVV2 {
        side: JupSide,
    }, // 14
    HumidiFiRouter {
        claimed_ms: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 15
    HumidiFiRouterV2 {
        router_id: u64,
        claimed_ms: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 16
    HumidiFiRouterV3 {
        router_id: u64,
        generation: u64,
        minted: u64,
        expiry: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 17
    ZeroFiSwapV3, // 18
    BisonFiMarketBackedV2 {
        a_to_b: bool,
    }, // 19
    GoonFiV4 {
        is_bid: bool,
    }, // 20
    BisonFiMarketBackedV3 {
        a_to_b: bool,
    }, // 21
    TesseraVV3 {
        side: JupSide,
    }, // 22
    ScorchV2 {
        swap_id: u128,
    }, // 23
    HumidiFiRouterToken {
        router_id: u32,
        generation: u32,
        minted: u64,
        ttl: u16,
        nonce: u64,
        flags: u8,
        token: [u8; 32],
        is_base_to_quote: bool,
    }, // 24
    ZeroFiSwapV4, // 25
    Manifest {
        side: JupSide,
    }, // 26
}

#[derive(Debug, Clone, BorshDeserialize)]
enum BisonFiPredictSide {
    Yes,
    No,
}

#[derive(Debug, Clone, BorshDeserialize)]
#[allow(dead_code)]
struct CandidateSwapWithBps {
    candidate_swap: CandidateSwap,
    bps: u32,
}

#[derive(Debug, Clone, BorshDeserialize)]
enum HyloSwapType {
    MintStable,
    RedeemStable,
    MintLever,
    RedeemLever,
    SwapStableToLever,
    SwapLeverToStable,
    StabilityPoolDeposit,
    StabilityPoolWithdraw,
}

#[derive(Debug, Clone, BorshDeserialize)]
enum PerenaTrancheKind {
    Junior,
    Senior,
}

#[derive(Debug, Clone, BorshDeserialize)]
enum SanctumSolsSwapType {
    Mint,
    Claim,
    ClaimHolding,
}

// The types above and below mirror idls/aggregator.json, order included. A step type that is
// missing here or has another layout makes the whole route unreadable, so the fill is refused.
#[derive(Debug, Clone, BorshDeserialize)]
#[allow(dead_code, clippy::enum_variant_names)]
enum Swap {
    Saber,                    // 0
    SaberAddDecimalsDeposit,  // 1
    SaberAddDecimalsWithdraw, // 2
    TokenSwap,                // 3
    Sencha,                   // 4
    Step,                     // 5
    Cropper,                  // 6
    Raydium,                  // 7
    Crema {
        a_to_b: bool,
    }, // 8
    Lifinity,                 // 9
    Mercurial,                // 10
    Cykura,                   // 11
    Serum {
        side: JupSide,
    }, // 12
    MarinadeDeposit,          // 13
    MarinadeUnstake,          // 14
    Aldrin {
        side: JupSide,
    }, // 15
    AldrinV2 {
        side: JupSide,
    }, // 16
    Whirlpool {
        a_to_b: bool,
    }, // 17
    Invariant {
        x_to_y: bool,
    }, // 18
    Meteora,                  // 19
    GooseFX,                  // 20
    DeltaFi {
        stable: bool,
    }, // 21
    Balansol,                 // 22
    MarcoPolo {
        x_to_y: bool,
    }, // 23
    Dradex {
        side: JupSide,
    }, // 24
    LifinityV2,               // 25
    RaydiumClmm,              // 26
    Openbook {
        side: JupSide,
    }, // 27
    Phoenix {
        side: JupSide,
    }, // 28
    Symmetry {
        from_token_id: u64,
        to_token_id: u64,
    }, // 29
    TokenSwapV2,              // 30
    HeliumTreasuryManagementRedeemV0, // 31
    StakeDexStakeWrappedSol,  // 32
    StakeDexSwapViaStake {
        bridge_stake_seed: u32,
    }, // 33
    GooseFXV2,                // 34
    Perps,                    // 35
    PerpsAddLiquidity,        // 36
    PerpsRemoveLiquidity,     // 37
    MeteoraDlmm,              // 38
    OpenBookV2 {
        side: JupSide,
    }, // 39
    RaydiumClmmV2,            // 40
    StakeDexPrefundWithdrawStakeAndDepositStake {
        bridge_stake_seed: u32,
    }, // 41
    Clone {
        pool_index: u8,
        quantity_is_input: bool,
        quantity_is_collateral: bool,
    }, // 42
    SanctumS {
        src_lst_value_calc_accs: u8,
        dst_lst_value_calc_accs: u8,
        src_lst_index: u32,
        dst_lst_index: u32,
    }, // 43
    SanctumSAddLiquidity {
        lst_value_calc_accs: u8,
        lst_index: u32,
    }, // 44
    SanctumSRemoveLiquidity {
        lst_value_calc_accs: u8,
        lst_index: u32,
    }, // 45
    RaydiumCP,                // 46
    WhirlpoolSwapV2 {
        a_to_b: bool,
        remaining_accounts_info: Option<RemainingAccountsInfo>,
    }, // 47
    OneIntro,                 // 48
    PumpWrappedBuy,           // 49
    PumpWrappedSell,          // 50
    PerpsV2,                  // 51
    PerpsV2AddLiquidity,      // 52
    PerpsV2RemoveLiquidity,   // 53
    MoonshotWrappedBuy,       // 54
    MoonshotWrappedSell,      // 55
    StabbleStableSwap,        // 56
    StabbleWeightedSwap,      // 57
    Obric {
        x_to_y: bool,
    }, // 58
    FoxBuyFromEstimatedCost,  // 59
    FoxClaimPartial {
        is_y: bool,
    }, // 60
    SolFi {
        is_quote_to_base: bool,
    }, // 61
    SolayerDelegateNoInit,    // 62
    SolayerUndelegateNoInit,  // 63
    TokenMill {
        side: JupSide,
    }, // 64
    DaosFunBuy,               // 65
    DaosFunSell,              // 66
    ZeroFi,                   // 67
    StakeDexWithdrawWrappedSol, // 68
    VirtualsBuy,              // 69
    VirtualsSell,             // 70
    Perena {
        in_index: u8,
        out_index: u8,
    }, // 71
    PumpSwapBuy,              // 72
    PumpSwapSell,             // 73
    Gamma,                    // 74
    MeteoraDlmmSwapV2 {
        remaining_accounts_info: RemainingAccountsInfo,
    }, // 75
    Woofi,                    // 76
    MeteoraDammV2,            // 77
    MeteoraDynamicBondingCurveSwap, // 78
    StabbleStableSwapV2,      // 79
    StabbleWeightedSwapV2,    // 80
    RaydiumLaunchlabBuy {
        share_fee_rate: u64,
    }, // 81
    RaydiumLaunchlabSell {
        share_fee_rate: u64,
    }, // 82
    BoopdotfunWrappedBuy,     // 83
    BoopdotfunWrappedSell,    // 84
    Plasma {
        side: JupSide,
    }, // 85
    GoonFi {
        is_bid: bool,
        blacklist_bump: u8,
    }, // 86
    HumidiFi {
        swap_id: u64,
        is_base_to_quote: bool,
    }, // 87
    MeteoraDynamicBondingCurveSwapWithRemainingAccounts, // 88
    TesseraV {
        side: JupSide,
    }, // 89
    PumpWrappedBuyV2,         // 90
    PumpWrappedSellV2,        // 91
    PumpSwapBuyV2,            // 92
    PumpSwapSellV2,           // 93
    Heaven {
        a_to_b: bool,
    }, // 94
    SolFiV2 {
        is_quote_to_base: bool,
    }, // 95
    Aquifer,                  // 96
    PumpWrappedBuyV3,         // 97
    PumpWrappedSellV3,        // 98
    PumpSwapBuyV3,            // 99
    PumpSwapSellV3,           // 100
    JupiterLendDeposit,       // 101
    JupiterLendRedeem,        // 102
    DefiTuna {
        a_to_b: bool,
        remaining_accounts_info: Option<RemainingAccountsInfo>,
    }, // 103
    AlphaQ {
        a_to_b: bool,
    }, // 104
    RaydiumV2,                // 105
    SarosDlmm {
        swap_for_y: bool,
    }, // 106
    Futarchy {
        side: JupSide,
    }, // 107
    MeteoraDammV2WithRemainingAccounts, // 108
    Obsidian,                 // 109
    WhaleStreet {
        side: JupSide,
    }, // 110
    DynamicV1 {
        candidate_swaps: Vec<CandidateSwap>,
        best_position: Option<u8>,
    }, // 111
    PumpWrappedBuyV4,         // 112
    PumpWrappedSellV4,        // 113
    CarrotIssue,              // 114
    CarrotRedeem,             // 115
    Manifest {
        side: JupSide,
    }, // 116
    BisonFi {
        a_to_b: bool,
    }, // 117
    HumidiFiV2 {
        swap_id: u64,
        is_base_to_quote: bool,
    }, // 118
    PerenaStar {
        is_mint: bool,
    }, // 119
    JupiterRfqV2 {
        side: JupSide,
        fill_data: Vec<u8>,
    }, // 120
    GoonFiV2 {
        is_bid: bool,
    }, // 121
    Scorch {
        swap_id: u128,
    }, // 122
    VaultLiquidUnstake {
        lst_amounts: [u64; 5],
        seed: u64,
    }, // 123
    XOrca,                    // 124
    Quantum {
        side: JupSide,
    }, // 125
    WhaleStreetV2 {
        side: JupSide,
        auth_amount_in: u64,
        auth: u64,
    }, // 126
    Riptide {
        amount_is_token_a: bool,
    }, // 127
    RunnerRodeo,              // 128
    TaurusFi {
        is_base_in: bool,
    }, // 129
    Omnipair,                 // 130
    MSwap,                    // 131
    Hylo {
        swap_type: HyloSwapType,
    }, // 132
    VoltrDeposit,             // 133
    VoltrWithdraw,            // 134
    SanctumSV2 {
        src_lst_value_calc_accs: u8,
        dst_lst_value_calc_accs: u8,
        src_lst_index: u32,
        dst_lst_index: u32,
    }, // 135
    LemmingsFi {
        is_base_in: bool,
    }, // 136
    ScaleVmmBuy,              // 137
    ScaleVmmSell,             // 138
    ScaleAmmBuy,              // 139
    ScaleAmmSell,             // 140
    BisonFiV2 {
        a_to_b: bool,
    }, // 141
    Trends,                   // 142
    HumaDeposit,              // 143
    HumaInstantWithdraw,      // 144
    Kipseli {
        is_base_to_quote: bool,
    }, // 145
    DynamicV2 {
        candidate_swaps: Vec<CandidateSwapWithBps>,
        max_split_quote_calls: u8,
        max_split_candidates: u8,
    }, // 146
    PumpSwapBuyV3WithCashbackClaim, // 147
    PumpSwapSellV3WithCashbackClaim, // 148
    PumpWrappedBuyV4WithCashbackClaim, // 149
    PumpWrappedSellV4WithCashbackClaim, // 150
    GoonFiV3 {
        is_bid: bool,
    }, // 151
    PumpWrappedBuyV5 {
        claim_cashback: bool,
    }, // 152
    PumpWrappedSellV5 {
        claim_cashback: bool,
    }, // 153
    ZeroFiSwapV2,             // 154
    BisonFiPredict {
        side: BisonFiPredictSide,
        is_buy: bool,
    }, // 155
    ByrealDynamicV3,          // 156
    Flux {
        swap_id: u64,
        base_to_quote: bool,
    }, // 157
    VaultLiquidSellLst,       // 158
    VaultLiquidBuyLst {
        lst_amount: u64,
    }, // 159
    KipseliV2 {
        is_base_to_quote: bool,
    }, // 160
    Deriverse {
        side: JupSide,
        instr_id: u32,
    }, // 161
    Hadron {
        is_x: bool,
    }, // 162
    BinaryFi,                 // 163
    Metric {
        zero_for_one: bool,
    }, // 164
    JupiterLendDexSwap {
        swap0to1: bool,
    }, // 165
    Gatorswap {
        base_to_quote: bool,
    }, // 166
    Flint {
        is_global: bool,
        taker_buy: bool,
    }, // 167
    Denali {
        base_to_quote: bool,
    }, // 168
    PerenaStarV2Deposit,      // 169
    PerenaStarV2WithdrawFromExternal {
        external_liquidity_source: u8,
    }, // 170
    SanctumSols {
        swap_type: SanctumSolsSwapType,
    }, // 171
    HyloV2 {
        swap_type: HyloSwapType,
    }, // 172
    SanctumPamm,              // 173
    Archer {
        side: JupSide,
    }, // 174
    TrenchWrappedBuy,         // 175
    TrenchWrappedSell,        // 176
    BisonFiMarketBacked {
        a_to_b: bool,
    }, // 177
    TesseraVV2 {
        side: JupSide,
    }, // 178
    Stableswap,               // 179
    BinaryFiV2,               // 180
    KipseliV3 {
        is_base_to_quote: bool,
    }, // 181
    PerenaStarV2TrancheDeposit {
        kind: PerenaTrancheKind,
    }, // 182
    PerenaStarV2TrancheWithdrawFromExternal {
        kind: PerenaTrancheKind,
        external_liquidity_source: Option<u8>,
    }, // 183
    Quay {
        sell_base: bool,
    }, // 184
    HumidiFiRouter {
        claimed_ms: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 185
    HumidiFiRouterV2 {
        router_id: u64,
        claimed_ms: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 186
    PumpWrappedBuyV6 {
        claim_cashback: bool,
        allow_partial_fill: bool,
    }, // 187
    HyloRouter,               // 188
    Memefun {
        quote_to_base: bool,
    }, // 189
    HumidiFiRouterV3 {
        router_id: u64,
        generation: u64,
        minted: u64,
        expiry: u64,
        seed_rng: [u8; 32],
        token: [u8; 16],
        is_base_to_quote: bool,
    }, // 190
    PumpWrappedBuyV7 {
        allow_partial_fill: bool,
        close_user_volume_accumulator: bool,
    }, // 191
    PumpWrappedSellV6 {
        close_user_volume_accumulator: bool,
    }, // 192
    PumpSwapBuyV4 {
        close_user_volume_accumulator: bool,
    }, // 193
    PumpSwapSellV4 {
        close_user_volume_accumulator: bool,
    }, // 194
    ZeroFiSwapV3,             // 195
    DenaliV2 {
        base_to_quote: bool,
    }, // 196
    QuantumV2 {
        side: JupSide,
    }, // 197
    DrFraudsworthSolBuy,      // 198
    DrFraudsworthSolSell {
        is_zig: bool,
    }, // 199
    DrFraudsworthSplBuy,      // 200
    DrFraudsworthSplSell,     // 201
    DrFraudsworthVaultConvert, // 202
    BisonFiMarketBackedV2 {
        a_to_b: bool,
    }, // 203
    GoonFiV4 {
        is_bid: bool,
    }, // 204
    BisonFiMarketBackedV3 {
        a_to_b: bool,
    }, // 205
    KipseliV4 {
        is_base_to_quote: bool,
    }, // 206
    ScorchV2 {
        swap_id: u128,
    }, // 207
    TesseraVV3 {
        side: JupSide,
    }, // 208
    QuantumV3 {
        side: JupSide,
    }, // 209
    MeteoraDlmmPro {
        remaining_accounts_info: RemainingAccountsInfo,
    }, // 210
    HyloRouterV2,             // 211
    BinaryFiV3,               // 212
    HadronV2 {
        is_x: bool,
    }, // 213
    ObsidianV2,               // 214
    RiptideV2 {
        amount_is_token_a: bool,
    }, // 215
    BinaryFiV4,               // 216
    LendReferralDepositUnderlying, // 217
    LendReferralRedeemToUnderlying, // 218
    LendReferralDepositFToken, // 219
    LendReferralRedeemToFToken, // 220
    RiseBuy,                  // 221
    RiseSell,                 // 222
    RiseLaunchBuy,            // 223
    RiseLaunchSell,           // 224
    SendfunLaunchpad {
        is_buy: bool,
    }, // 225
    SendfunDex {
        is_buy: bool,
    }, // 226
    HumidiFiRouterToken {
        router_id: u32,
        generation: u32,
        minted: u64,
        ttl: u16,
        nonce: u64,
        flags: u8,
        token: [u8; 32],
        is_base_to_quote: bool,
    }, // 227
    ZeroFiSwapV4,             // 228
    Magpi {
        buy_base: bool,
    }, // 229
}

#[derive(Debug, Clone, BorshDeserialize)]
struct RoutePlanStep {
    swap: Swap,
    percent: u8,
    input_index: u8,
    output_index: u8,
}

#[derive(Debug, Clone, BorshDeserialize)]
struct RoutePlanStepV2 {
    swap: Swap,
    bps: u16,
    input_index: u8,
    output_index: u8,
}

impl From<RoutePlanStep> for RoutePlanStepV2 {
    fn from(step: RoutePlanStep) -> Self {
        Self {
            swap: step.swap,
            bps: step.percent as u16 * 100,
            input_index: step.input_index,
            output_index: step.output_index,
        }
    }
}

// The ten route variants that we read share three wire layouts. `deser` ignores trailing
// bytes, and `shared_accounts_*` only prefixes a `u8` id, so one struct per
// layout covers them all. Exact-out variants put an out_amount where exact-in
// puts in_amount — same width, different meaning (see `RouteShape::exact_in`).

/// route / exact_out_route (+ their `shared_accounts_*` forms).
#[derive(BorshDeserialize)]
struct V1Args {
    route_plan: Vec<RoutePlanStep>,
    amount: u64,
    #[allow(dead_code)]
    quoted_amount: u64,
    #[allow(dead_code)]
    slippage_bps: u16,
    platform_fee_bps: u8,
}

/// `*_with_token_ledger`: the amount comes from the ledger, not the args.
#[derive(BorshDeserialize)]
struct V1LedgerArgs {
    route_plan: Vec<RoutePlanStep>,
    #[allow(dead_code)]
    quoted_amount: u64,
    #[allow(dead_code)]
    slippage_bps: u16,
    platform_fee_bps: u8,
}

/// All four v2 variants: fixed prefix, `route_plan` last.
#[derive(BorshDeserialize)]
struct V2Args {
    amount: u64,
    #[allow(dead_code)]
    quoted_amount: u64,
    #[allow(dead_code)]
    slippage_bps: u16,
    platform_fee_bps: u16,
    #[allow(dead_code)]
    positive_slippage_bps: u16,
    route_plan: Vec<RoutePlanStepV2>,
}

/// Which wire layout a route discriminator uses.
#[derive(Clone, Copy)]
struct RouteShape {
    /// `shared_accounts_*` prefixes the args with a `u8` id.
    id_prefix: bool,
    /// v2 layout ([`V2Args`]) rather than v1.
    v2: bool,
    /// `*_with_token_ledger` ([`V1LedgerArgs`]); never set for v2.
    ledger: bool,
    /// The leading amount is the route's *input*. Exact-out variants carry an
    /// out_amount there instead, which says nothing about the input.
    exact_in: bool,
}

fn route_shape(disc: [u8; 8]) -> Option<RouteShape> {
    let (id_prefix, v2, ledger, exact_in) = match disc {
        ROUTE => (false, false, false, true),
        EXACT_OUT_ROUTE => (false, false, false, false),
        ROUTE_WITH_TOKEN_LEDGER => (false, false, true, false),
        SHARED_ACCOUNTS_ROUTE => (true, false, false, true),
        SHARED_ACCOUNTS_EXACT_OUT_ROUTE => (true, false, false, false),
        SHARED_ACCOUNTS_ROUTE_WITH_TOKEN_LEDGER => (true, false, true, false),
        ROUTE_V2 => (false, true, false, true),
        EXACT_OUT_ROUTE_V2 => (false, true, false, false),
        SHARED_ACCOUNTS_ROUTE_V2 => (true, true, false, true),
        SHARED_ACCOUNTS_EXACT_OUT_ROUTE_V2 => (true, true, false, false),
        _ => return None,
    };
    Some(RouteShape {
        id_prefix,
        v2,
        ledger,
        exact_in,
    })
}

/// Split a route instruction into its shape and its Borsh args (past the
/// discriminator and any `shared_accounts_*` id byte).
fn split_route_args(data: &[u8]) -> Option<(RouteShape, &[u8])> {
    let disc: [u8; 8] = data.get(..8)?.try_into().ok()?;
    let shape = route_shape(disc)?;
    Some((shape, data.get(8 + shape.id_prefix as usize..)?))
}

/// Decode the fill of a Jupiter route. Returns `None` unless the route plan
/// parses and holds exactly one `JupiterRfqV2` step that decodes; no byte scanning.
pub fn decode_jupiter_rfq_fill(data: &[u8]) -> Option<(FillExactInInstruction, FillAnalysis)> {
    let (plan, route_in) = parse_route(data)?;
    let mut fills = plan
        .iter()
        .enumerate()
        .filter_map(|(i, step)| match &step.swap {
            Swap::JupiterRfqV2 { side, fill_data } => Some((side, fill_data, &plan[..=i])),
            _ => None,
        });
    let (Some((side, fill_data, steps)), None) = (fills.next(), fills.next()) else {
        return None;
    };
    let in_amount = route_in.and_then(|amount| step_input(amount, steps));
    try_decode_rfq_fill(side, fill_data, in_amount)
}

/// What the last of these steps takes in, if it spends the first token. The chain gives every
/// step its share rounded down, and the one that completes 100 % gets the rest.
fn step_input(route_in: u64, steps: &[RoutePlanStepV2]) -> Option<u64> {
    let (last, before) = steps.split_last()?;
    if last.input_index != 0 {
        return None;
    }
    let share = |step: &RoutePlanStepV2| (route_in as u128 * step.bps as u128 / 10_000) as u64;
    let (mut left, mut left_bps) = (route_in, 10_000u16);
    for step in before.iter().filter(|step| step.input_index == 0) {
        left_bps = left_bps.checked_sub(step.bps)?;
        left -= share(step);
    }
    match left_bps.checked_sub(last.bps)? {
        0 => Some(left),
        _ => Some(share(last)),
    }
}

pub fn extract_platform_fee_bps(data: &[u8]) -> Option<u16> {
    let (shape, args) = split_route_args(data)?;
    Some(if shape.v2 {
        deser::<V2Args>(args)?.platform_fee_bps
    } else if shape.ledger {
        deser::<V1LedgerArgs>(args)?.platform_fee_bps as u16
    } else {
        deser::<V1Args>(args)?.platform_fee_bps as u16
    })
}

/// The steps of a route, and its input if the instruction tells it.
fn parse_route(data: &[u8]) -> Option<(Vec<RoutePlanStepV2>, Option<u64>)> {
    let (shape, args) = split_route_args(data)?;
    let from_v1 = |plan: Vec<RoutePlanStep>| plan.into_iter().map(Into::into).collect();
    let (plan, amount): (Vec<RoutePlanStepV2>, _) = if shape.v2 {
        let a = deser::<V2Args>(args)?;
        (a.route_plan, Some(a.amount))
    } else if shape.ledger {
        (from_v1(deser::<V1LedgerArgs>(args)?.route_plan), None)
    } else {
        let a = deser::<V1Args>(args)?;
        (from_v1(a.route_plan), Some(a.amount))
    };
    // Only an exact-in route's leading amount is the route input. A step that pays back into the
    // first token lets a later step take in more than that, so the amount is unknown then.
    let known = shape.exact_in && plan.iter().all(|step| step.output_index != 0);
    Some((plan, amount.filter(|_| known)))
}

fn to_rfq_side(side: &JupSide) -> Side {
    match side {
        JupSide::Bid => Side::Bid,
        JupSide::Ask => Side::Ask,
    }
}

fn try_decode_rfq_fill(
    jup_side: &JupSide,
    fill_data: &[u8],
    in_amount: Option<u64>,
) -> Option<(FillExactInInstruction, FillAnalysis)> {
    let params = deser::<FillExactInParams>(fill_data)?;
    // `amount_in_atoms` is 0 when the instruction does not tell what this leg takes in, for
    // example when it is not the first leg. The sweep returns zeros then, but the params are
    // still surfaced.
    let ix = FillExactInInstruction {
        taker_side: to_rfq_side(jup_side),
        amount_in_atoms: in_amount.unwrap_or(0),
        params,
    };
    let analysis = analyze_fill(&ix).ok()?;

    if in_amount.is_some() && analysis.total_lots_filled == 0 {
        return None;
    }
    Some((ix, analysis))
}
