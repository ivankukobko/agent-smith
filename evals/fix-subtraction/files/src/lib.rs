/// Adds `b` to `a`.
pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

/// Subtracts `b` from `a`.
pub fn sub(a: i64, b: i64) -> i64 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 3), 5);
    }

    #[test]
    fn subtracts() {
        assert_eq!(sub(5, 3), 2);
        assert_eq!(sub(0, 4), -4);
    }
}
