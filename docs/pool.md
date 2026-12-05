# wQNTA / SOL liquidity pool (Solana mainnet)

> **Disclosure:** The initial 210,000 wQNTA (1% of the 21,000,000 QNTA max supply) seeded into this pool is a
> **pre-bridge reserve**. It was minted before the QNTA bridge went live and will be backed 1:1 by QNTA locked
> in the bridge when the bridge goes live. All later wQNTA is minted only against QNTA locked in the bridge.

| Field | Value |
|---|---|
| Venue | Meteora DAMM v2 (CP-AMM, program `cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG`), customizable pool, full price range (constant-product) |
| Pool address | `vRFvzKPLN7ueV7EXypaRxWCB7wRrtoPSBc9dR2fmyUK` |
| Token A | wQNTA `6BWWdhKPgCwgD9NRvFHXjkuoSxpCxJ4oPWpiWAVSZRDd` (Token-2022, 8 decimals) |
| Token B | WSOL `So11111111111111111111111111111111111111112` |
| Vault A (wQNTA) | `3BK5oepnCebveZj785L3ea4aS5iVcNzq46pbAdepP6LG` - 210,000 wQNTA |
| Vault B (SOL) | `EgLpnpxSgncZABqBgubYTCuYUp7EqWaqfLZKMeefYLxU` - 0.5 SOL |
| Starting price | 0.0000023809524 SOL per wQNTA (= 420,000 wQNTA per SOL) |
| Trading fee | 1% static base fee, fees collected in SOL (OnlyB), no dynamic fee |
| Position | `3pWtJKLEUEonNQM27CxHyigBUCFsfVQbr5e3XzY94LjC` (position NFT mint `AxW1cuAZVqryHntZcq5jKovjeZWojXLEnvLPqeHksuNX`, owner F4Hp) |
| Liquidity lock | 100% **permanently locked** in the same transaction (`permanent_lock_position`). On-chain: position unlocked liquidity = 0, vested = 0, permanently locked = 1890228828254666173110473361746 = total pool liquidity. The liquidity can never be withdrawn; only trading fees can be claimed by the position owner. |
| Mint authority | F4HpJ9q4RUvVNp53LKDtPB52KFTVGN2ui9q7ZmnjUe5D (kept for the bridge; freeze authority: none) |

## Transactions (2026-12-04, ET)

1. Mint 210,000 wQNTA pre-bridge reserve to F4Hp ATA `HPCRpA7Ls3UQTSx9pBP8HUakE2tWX7KndiTGq1VsX7kE`
   `dVEEhCkS783eMu5DSU3MPEBmraqMTbBL9U7PDNJkLkpHdbAk6TEc1aFNVgtGNZt9DTVLF9xEzfE3CAPox8xkYsD`
   https://solscan.io/tx/dVEEhCkS783eMu5DSU3MPEBmraqMTbBL9U7PDNJkLkpHdbAk6TEc1aFNVgtGNZt9DTVLF9xEzfE3CAPox8xkYsD
2. Create pool + deposit 210,000 wQNTA / 0.5 SOL + permanent lock of 100% of liquidity (single tx)
   `63TpmRDzPNTEhhFHmwXggLyP8QMMWKyTeyvZvQonq2EfPvfimFbjAzd7aopvVDLtm3tfaLPbYhuKL1HpFzXD9Jam`
   https://solscan.io/tx/63TpmRDzPNTEhhFHmwXggLyP8QMMWKyTeyvZvQonq2EfPvfimFbjAzd7aopvVDLtm3tfaLPbYhuKL1HpFzXD9Jam

## Cost

- SOL deposited into pool: 0.500000000
- Pool/position/vault rent + tx fees: 0.016517840 (no venue creation fee on DAMM v2; Raydium CPMM charges 0.15 SOL)
- Mint step (ATA rent + fee): 0.001520040
- Total SOL out of F4Hp: 0.518037879. F4Hp balance: 0.981867554 -> 0.463829675 SOL

## Links

- Meteora: https://app.meteora.ag/dammv2/vRFvzKPLN7ueV7EXypaRxWCB7wRrtoPSBc9dR2fmyUK
- Solscan pool: https://solscan.io/account/vRFvzKPLN7ueV7EXypaRxWCB7wRrtoPSBc9dR2fmyUK
- Jupiter: https://jup.ag/swap/SOL-6BWWdhKPgCwgD9NRvFHXjkuoSxpCxJ4oPWpiWAVSZRDd (routing confirmed via quote API)
- DexScreener: https://dexscreener.com/solana/vRFvzKPLN7ueV7EXypaRxWCB7wRrtoPSBc9dR2fmyUK (indexes after first trades)
