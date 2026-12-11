pub mod receipt;

/// One line of an order.
pub struct Item {
    pub price_cents: u64,
    pub quantity: u64,
}

/// What the whole order costs, in cents.
pub fn calc_total(items: &[Item]) -> u64 {
    items.iter().map(|i| i.price_cents * i.quantity).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals() {
        let items = [
            Item { price_cents: 250, quantity: 2 },
            Item { price_cents: 100, quantity: 1 },
        ];
        assert_eq!(calc_total(&items), 600);
    }
}
