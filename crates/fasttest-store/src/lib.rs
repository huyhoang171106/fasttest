//! SQLite WAL store (ARCHITECTURE §7, ADR-010/011).
//! P0 scaffold: migration 0001 is P0 task 5 per ROADMAP.md.

#[cfg(test)]
mod tests {
    #[test]
    fn scaffold_compiles() {
        let version = fasttest_core::SCHEMA_VERSION;
        assert_eq!(version, 1);
    }
}
