pub fn zed() -> i32 {
    7
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zed_is_7() {
        assert_eq!(zed(), 7);
    }

    #[test]
    fn zed_positive() {
        assert!(zed() > 0);
    }

    #[test]
    fn zed_double() {
        assert_eq!(2 * zed(), 14);
    }

    #[test]
    fn zed_not_zero() {
        assert_ne!(zed(), 0);
    }
}
