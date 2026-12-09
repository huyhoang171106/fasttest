//! Process supervisor (ARCHITECTURE §3, ADR-003/004).
//! P0 scaffold: the rustix API probe (ADR-003 gate) is P0 task 1.

#[cfg(test)]
mod tests {
    #[test]
    fn scaffold_compiles() {
        let version = fasttest_core::SCHEMA_VERSION;
        assert_eq!(version, 1);
    }
}
