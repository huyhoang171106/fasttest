pub fn value() -> i32 {
    41
}

pub fn add_one(v: i32) -> i32 {
    v + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_is_41() {
        assert_eq!(value(), 41);
    }

    #[test]
    fn add_one_increment() {
        assert_eq!(add_one(value()), 42);
    }

    #[test]
    fn add_one_zero() {
        assert_eq!(add_one(0), 1);
    }
}
