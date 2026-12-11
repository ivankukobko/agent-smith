use crate::{Item, calc_total};

/// The last line of a receipt.
pub fn total_line(items: &[Item]) -> String {
    let cents = calc_total(items);
    format!("Total: {}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_total() {
        let items = [Item { price_cents: 1999, quantity: 1 }];
        assert_eq!(total_line(&items), "Total: 19.99");
    }
}
