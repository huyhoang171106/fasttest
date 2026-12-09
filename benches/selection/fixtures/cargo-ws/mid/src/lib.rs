pub fn mid() -> i32 {
    core::add_one(core::value())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_is_42() {
        assert_eq!(mid(), 42);
    }

    #[test]
    fn mid_positive() {
        assert!(mid() > 0);
    }
}
