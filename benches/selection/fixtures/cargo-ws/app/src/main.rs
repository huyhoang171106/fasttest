fn main() {
    assert_eq!(mid::mid(), 42);
    println!("ok");
}

#[cfg(test)]
mod tests {
    #[test]
    fn app_is_42() {
        assert_eq!(mid::mid(), 42);
    }

    #[test]
    fn app_positive() {
        assert!(mid::mid() > 0);
    }
}
