//! Shared LiteSVM helpers for ore-stake steel-fuzz tests.
//! Loads the real SBF program from a fresh `cargo-build-sbf` output (or
//! `ORE_STAKE_SO`) so instruction handlers run under LiteSVM without a host
//! builtin bridge.

#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use bytemuck::Pod;
use ore_mint_api::consts::{MINT_ADDRESS, TOKEN_DECIMALS};
use ore_stake_api::consts::{STAKE, TREASURY, VESTING};
use ore_stake_api::state::{Stake, Treasury, Vesting};
use solana_program::program_option::COption;
use solana_program::program_pack::Pack;
use steel::{AccountDeserialize, Discriminator, Numeric};
use steel_fuzz::instruction_error;
use steel_fuzz::solana_sdk::account::Account;
use steel_fuzz::solana_sdk::clock::Clock;
use steel_fuzz::solana_sdk::instruction::{AccountMeta, Instruction, InstructionError};
use steel_fuzz::solana_sdk::native_token::LAMPORTS_PER_SOL;
use steel_fuzz::solana_sdk::pubkey::Pubkey;
use steel_fuzz::solana_sdk::signature::Keypair;
use steel_fuzz::solana_sdk::signer::Signer;
use steel_fuzz::{FuzzEnv, TxOutcome};

pub const PROGRAM_SO_ENV: &str = "ORE_STAKE_SO";

static BUILT_PROGRAM_SO: OnceLock<Result<PathBuf, String>> = OnceLock::new();

pub fn deploy_ore_stake(env: &mut FuzzEnv) {
    let path = resolve_program_so();
    env.deploy_program_from_file(ore_stake_api::ID, &path)
        .unwrap_or_else(|err| panic!("load ore-stake .so from {}: {err}", path.display()));
}

fn resolve_program_so() -> PathBuf {
    if let Ok(path) = std::env::var(PROGRAM_SO_ENV) {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "{PROGRAM_SO_ENV}={} is not a file",
            path.display()
        );
        return path;
    }

    BUILT_PROGRAM_SO
        .get_or_init(build_program_so)
        .clone()
        .unwrap_or_else(|err| panic!("{err}"))
}

/// Builds once per test binary; Cargo's lock + atomic deploy write keep parallel binaries safe.
fn build_program_so() -> Result<PathBuf, String> {
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("deploy");
    let so_path = out_dir.join("ore_stake.so");

    let status = Command::new("cargo-build-sbf")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .arg("--sbf-out-dir")
        .arg(&out_dir)
        .status();

    match status {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "cargo-build-sbf not found on PATH. Install the Solana CLI \
             (https://docs.solanalabs.com/cli/install) so `cargo-build-sbf` \
             is available, or set {PROGRAM_SO_ENV}=/path/to/ore_stake.so to \
             skip the build."
        )),
        Err(err) => Err(format!("failed to spawn cargo-build-sbf: {err}")),
        Ok(status) if !status.success() => Err(format!(
            "cargo-build-sbf failed with {status}. \
             Fix the SBF build or set {PROGRAM_SO_ENV}=/path/to/ore_stake.so."
        )),
        Ok(_) if !so_path.is_file() => Err(format!(
            "cargo-build-sbf succeeded but {} is missing",
            so_path.display()
        )),
        Ok(_) => Ok(so_path),
    }
}

pub fn install_ore_mint(env: &mut FuzzEnv, mint_authority: &Pubkey) {
    let rent = env
        .svm()
        .minimum_balance_for_rent_exemption(spl_token::state::Mint::LEN);
    let mut data = vec![0u8; spl_token::state::Mint::LEN];
    spl_token::state::Mint {
        mint_authority: COption::Some(*mint_authority),
        supply: 0,
        decimals: TOKEN_DECIMALS,
        is_initialized: true,
        freeze_authority: COption::None,
    }
    .pack_into_slice(&mut data);
    env.set_account(
        MINT_ADDRESS,
        Account {
            lamports: rent,
            data,
            owner: spl_token::id(),
            executable: false,
            rent_epoch: 0,
        },
    );
}

pub fn mint_ore_to(env: &mut FuzzEnv, authority: &Keypair, destination: &Pubkey, amount: u64) {
    let ix = spl_token::instruction::mint_to(
        &spl_token::id(),
        &MINT_ADDRESS,
        destination,
        &authority.pubkey(),
        &[],
        amount,
    )
    .expect("mint_to ix");
    let outcome = env.execute_instruction(ix, &[authority]);
    assert!(
        outcome.is_ok(),
        "mint_to failed: {:?}",
        outcome.as_ref().err()
    );
}

pub fn ensure_ata(env: &mut FuzzEnv, owner: &Pubkey) -> Pubkey {
    let ata = spl_associated_token_account::get_associated_token_address(owner, &MINT_ADDRESS);
    if env.get_account(&ata).is_some() {
        return ata;
    }
    let ix = spl_associated_token_account::instruction::create_associated_token_account(
        &env.payer_pubkey(),
        owner,
        &MINT_ADDRESS,
        &spl_token::id(),
    );
    let outcome = env.execute(&[ix], &[]);
    assert!(
        outcome.is_ok(),
        "create_ata failed: {:?}",
        outcome.as_ref().err()
    );
    ata
}

pub fn token_amount(env: &FuzzEnv, token_account: &Pubkey) -> u64 {
    let account = env
        .get_account(token_account)
        .unwrap_or_else(|| panic!("missing token account {token_account}"));
    spl_token::state::Account::unpack(&account.data)
        .unwrap_or_else(|err| panic!("unpack token {token_account}: {err}"))
        .amount
}

pub fn read_account<T: AccountDeserialize + Discriminator + Pod>(
    env: &FuzzEnv,
    address: &Pubkey,
) -> T {
    let account = env
        .get_account(address)
        .unwrap_or_else(|| panic!("missing account {address}"));
    assert_eq!(account.owner, ore_stake_api::ID, "owner {address}");
    *T::try_from_bytes(&account.data).unwrap_or_else(|err| {
        panic!("decode account {address}: {err:?}");
    })
}

pub fn try_read_account<T: AccountDeserialize + Discriminator + Pod>(
    env: &FuzzEnv,
    address: &Pubkey,
) -> Option<T> {
    let account = env.get_account(address)?;
    if account.owner != ore_stake_api::ID || account.data.is_empty() {
        return None;
    }
    T::try_from_bytes(&account.data).ok().copied()
}

pub fn fund_keypair(env: &mut FuzzEnv) -> Keypair {
    let kp = Keypair::new();
    assert!(env.airdrop(&kp.pubkey(), 10 * LAMPORTS_PER_SOL).is_ok());
    kp
}

/// Fully initialized protocol: mint, Init, and optional funded stakers.
pub struct Harness {
    pub env: FuzzEnv,
    pub mint_authority: Keypair,
    pub distributor: Keypair,
    pub stakers: Vec<Keypair>,
}

impl Harness {
    pub fn new(staker_count: usize, ore_per_staker: u64, distributor_ore: u64) -> Self {
        let mut env = FuzzEnv::new();
        deploy_ore_stake(&mut env);

        let mint_authority = env.payer().insecure_clone();
        install_ore_mint(&mut env, &mint_authority.pubkey());

        let init_ix = ore_stake_api::sdk::init(mint_authority.pubkey());
        let outcome = env.execute_instruction(init_ix, &[]);
        assert!(outcome.is_ok(), "init failed: {:?}", outcome.as_ref().err());

        let distributor = fund_keypair(&mut env);
        let distributor_ata = ensure_ata(&mut env, &distributor.pubkey());
        if distributor_ore > 0 {
            mint_ore_to(&mut env, &mint_authority, &distributor_ata, distributor_ore);
        }

        let mut stakers = Vec::with_capacity(staker_count);
        for _ in 0..staker_count {
            let staker = fund_keypair(&mut env);
            let ata = ensure_ata(&mut env, &staker.pubkey());
            if ore_per_staker > 0 {
                mint_ore_to(&mut env, &mint_authority, &ata, ore_per_staker);
            }
            stakers.push(staker);
        }

        Self {
            env,
            mint_authority,
            distributor,
            stakers,
        }
    }

    pub fn treasury(&self) -> Treasury {
        read_account(&self.env, &ore_stake_api::state::treasury_pda().0)
    }

    pub fn vesting(&self) -> Vesting {
        read_account(&self.env, &ore_stake_api::state::vesting_pda().0)
    }

    pub fn treasury_tokens_balance(&self) -> u64 {
        token_amount(&self.env, &ore_stake_api::state::treasury_tokens_address())
    }

    pub fn stake_of(&self, authority: &Pubkey) -> Option<Stake> {
        try_read_account(&self.env, &ore_stake_api::state::stake_pda(*authority).0)
    }

    pub fn set_allow_permissionless_compound(&mut self, authority: &Pubkey, allow: u64) {
        set_allow_permissionless_compound(&mut self.env, authority, allow);
    }

    pub fn exec_ok(&mut self, ix: Instruction, signers: &[&Keypair]) {
        let outcome = self.env.execute_instruction(ix, signers);
        assert!(
            outcome.is_ok(),
            "instruction failed: {:?}",
            outcome.as_ref().err()
        );
    }
}

/// Protocol invariants checked after every successful fuzz step.
///
/// Solvency uses the treasury rewards vault (not stake ATAs): outstanding
/// unclaimed rewards plus remaining unvested tokens must never exceed the
/// vault balance. Stake deposits live in per-staker ATAs and are checked via
/// conservation against `treasury.total_staked`.
pub fn check_invariants(
    env: &FuzzEnv,
    staker_authorities: &[Pubkey],
    prev_rewards_factor: Numeric,
) -> Result<Numeric, String> {
    let treasury_addr = ore_stake_api::state::treasury_pda().0;
    let vesting_addr = ore_stake_api::state::vesting_pda().0;
    let treasury = read_account::<Treasury>(env, &treasury_addr);
    let vesting = read_account::<Vesting>(env, &vesting_addr);

    if treasury.rewards_factor < prev_rewards_factor {
        return Err(format!(
            "rewards_factor decreased: {:?} -> {:?}",
            prev_rewards_factor, treasury.rewards_factor
        ));
    }

    if vesting.vested_amount > vesting.initial_amount {
        return Err(format!(
            "vesting conservation broken: vested {} > initial {}",
            vesting.vested_amount, vesting.initial_amount
        ));
    }

    let mut sum_balances: u64 = 0;
    let mut sum_rewards: u64 = 0;
    for authority in staker_authorities {
        let stake_addr = ore_stake_api::state::stake_pda(*authority).0;
        if let Some(stake) = try_read_account::<Stake>(env, &stake_addr) {
            sum_balances = sum_balances
                .checked_add(stake.balance)
                .ok_or_else(|| "balance sum overflow".to_string())?;

            // Credited rewards plus lazily accrued, not-yet-written pending.
            let mut owed = stake.rewards;
            if treasury.rewards_factor > stake.rewards_factor {
                let pending = ((treasury.rewards_factor - stake.rewards_factor)
                    * Numeric::from_u64(stake.balance))
                .to_u64();
                owed = owed
                    .checked_add(pending)
                    .ok_or_else(|| "pending rewards overflow".to_string())?;
            }
            sum_rewards = sum_rewards
                .checked_add(owed)
                .ok_or_else(|| "rewards sum overflow".to_string())?;

            let stake_tokens = spl_associated_token_account::get_associated_token_address(
                &stake_addr,
                &MINT_ADDRESS,
            );
            if let Some(account) = env.get_account(&stake_tokens) {
                if account.owner == spl_token::id() && !account.data.is_empty() {
                    let amount = spl_token::state::Account::unpack(&account.data)
                        .map_err(|e| format!("stake token unpack: {e}"))?
                        .amount;
                    if amount < stake.balance {
                        return Err(format!(
                            "stake ATA under-reserved for {authority}: ata={amount} balance={}",
                            stake.balance
                        ));
                    }
                }
            }
        }
    }

    if sum_balances != treasury.total_staked {
        return Err(format!(
            "accounting conservation broken: sum(balances)={sum_balances} total_staked={}",
            treasury.total_staked
        ));
    }

    let unvested = vesting.initial_amount.saturating_sub(vesting.vested_amount);
    let vault = token_amount(env, &ore_stake_api::state::treasury_tokens_address());
    // vault >= Σ(stake.rewards + pending) + unvested
    let obligated = sum_rewards.saturating_add(unvested);
    if vault < obligated {
        return Err(format!(
            "treasury vault insolvent: vault={vault} < credited+pending+unvested={obligated} \
             (owed={sum_rewards}, unvested={unvested})"
        ));
    }

    Ok(treasury.rewards_factor)
}

pub fn stake_seeds(authority: &Pubkey) -> Vec<Vec<u8>> {
    vec![STAKE.to_vec(), authority.to_bytes().to_vec()]
}

pub fn treasury_seeds() -> Vec<Vec<u8>> {
    vec![TREASURY.to_vec()]
}

pub fn vesting_seeds() -> Vec<Vec<u8>> {
    vec![VESTING.to_vec()]
}

pub fn lamports(env: &FuzzEnv, address: &Pubkey) -> u64 {
    env.get_account(address)
        .unwrap_or_else(|| panic!("missing account {address}"))
        .lamports
}

pub fn warp_forward(env: &mut FuzzEnv, seconds: i64) {
    let mut clock: Clock = env.clock();
    clock.unix_timestamp = clock.unix_timestamp.saturating_add(seconds);
    clock.slot = clock.slot.saturating_add(1);
    env.set_clock(clock);
}

pub fn replace_account(ix: &Instruction, index: usize, pubkey: Pubkey) -> Instruction {
    let mut ix = ix.clone();
    let meta = &mut ix.accounts[index];
    *meta = if meta.is_writable {
        AccountMeta::new(pubkey, meta.is_signer)
    } else {
        AccountMeta::new_readonly(pubkey, meta.is_signer)
    };
    ix
}

pub fn assert_ix_error(outcome: &TxOutcome, expected: InstructionError, label: &str) {
    assert!(outcome.is_err(), "{label} should reject, got ok");
    let actual = instruction_error(outcome);
    assert_eq!(
        actual.as_ref(),
        Some(&expected),
        "{label} returned {actual:?}, expected {expected:?}"
    );
}

pub fn stake_tokens_address(authority: &Pubkey) -> Pubkey {
    let stake = ore_stake_api::state::stake_pda(*authority).0;
    spl_associated_token_account::get_associated_token_address(&stake, &MINT_ADDRESS)
}

pub fn set_allow_permissionless_compound(env: &mut FuzzEnv, authority: &Pubkey, allow: u64) {
    let stake_addr = ore_stake_api::state::stake_pda(*authority).0;
    let mut account = env.get_account(&stake_addr).expect("stake account");
    let mut stake: Stake = bytemuck::pod_read_unaligned(&account.data[8..]);
    stake.allow_permissionless_compound = allow;
    account.data[8..].copy_from_slice(bytemuck::bytes_of(&stake));
    env.set_account(stake_addr, account);
}

pub fn install_dummy_mint(env: &mut FuzzEnv, mint: &Pubkey) {
    let rent = env
        .svm()
        .minimum_balance_for_rent_exemption(spl_token::state::Mint::LEN);
    let mut data = vec![0u8; spl_token::state::Mint::LEN];
    spl_token::state::Mint {
        mint_authority: COption::None,
        supply: 0,
        decimals: TOKEN_DECIMALS,
        is_initialized: true,
        freeze_authority: COption::None,
    }
    .pack_into_slice(&mut data);
    env.set_account(
        *mint,
        Account {
            lamports: rent,
            data,
            owner: spl_token::id(),
            executable: false,
            rent_epoch: 0,
        },
    );
}
