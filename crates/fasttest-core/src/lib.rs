//! Pure domain core for fasttest (ARCHITECTURE §2). No I/O.
//! P0 scaffold: contract constants only; model types and
//! `RunStatus::derive` land in P0 tasks 4-5 per ROADMAP.md.

/// Public-contract schema version (CONTRACTS.md).
pub const SCHEMA_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::SCHEMA_VERSION;

    #[test]
    fn schema_version_is_contract_v1() {
        assert_eq!(SCHEMA_VERSION, 1);
    }
}
