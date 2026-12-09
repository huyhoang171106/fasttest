pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

/// Adds numbers.
///
/// ```
/// assert_eq!(probe::add(2, 2), 4);
/// ```
pub fn documented() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_one() {
        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn passes_two() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    #[ignore]
    fn ignored_one() {
        panic!("never runs");
    }
}
