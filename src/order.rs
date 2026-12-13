//! Receipts, and splitting their total between the people who ordered.
//! All money is whole cents.

use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use regex::Regex;

pub type Cents = i64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub quantity: u32,
    pub name: String,
    pub detail: String,
    /// Printed price: either for the whole line or for each one. See [`Receipt::units`].
    pub price: Cents,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub lines: Vec<Line>,
    pub subtotal: Cents,
    /// What was charged, after discounts.
    pub total: Cents,
    /// Promo codes and other amounts taken off, as a positive number.
    pub discounts: Cents,
}

/// One claimable thing. A line with quantity 2 becomes two units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub detail: String,
    /// Share of the total before discounts, including fees, tax and tip.
    pub owed: Cents,
}

impl Receipt {
    /// What the order cost before discounts. This is the amount that gets split.
    pub fn full_total(&self) -> Cents {
        self.total + self.discounts
    }

    /// Split the full total in proportion to price. The units always add up to exactly that.
    ///
    /// Fails if the items don't add up to the subtotal, which means the receipt was misread.
    pub fn units(&self) -> Result<Vec<Unit>> {
        ensure!(!self.lines.is_empty(), "no items found");
        ensure!(
            self.subtotal > 0 && self.total > 0,
            "missing subtotal or total"
        );
        ensure!(self.discounts >= 0, "a discount has the wrong sign");
        // Fees, tax and tip only add to the subtotal, so a lower total means a missed discount.
        ensure!(
            self.full_total() >= self.subtotal,
            "the total before discounts, {}, is less than the subtotal, {}",
            dollars(self.full_total()),
            dollars(self.subtotal)
        );
        ensure!(
            self.lines
                .iter()
                .all(|l| (1..=100).contains(&l.quantity) && l.price >= 0),
            "an item has an implausible quantity or price"
        );

        let as_line_totals: Cents = self.lines.iter().map(|l| l.price).sum();
        let as_unit_prices: Cents = self
            .lines
            .iter()
            .map(|l| l.price * Cents::from(l.quantity))
            .sum();
        // Receipts differ on which price they print, so let the subtotal decide.
        let per_unit = if as_line_totals == self.subtotal {
            false
        } else if as_unit_prices == self.subtotal {
            true
        } else {
            bail!(
                "items add up to {}, but the subtotal is {}",
                dollars(as_line_totals),
                dollars(self.subtotal)
            );
        };

        let mut units = Vec::new();
        let mut weights = Vec::new();
        for line in &self.lines {
            let n = line.quantity as usize;
            let prices = if per_unit {
                vec![line.price; n]
            } else {
                allocate(line.price, &vec![1; n])
            };
            for price in prices {
                weights.push(price);
                units.push(Unit {
                    name: line.name.clone(),
                    detail: line.detail.clone(),
                    owed: 0,
                });
            }
        }
        for (unit, owed) in units.iter_mut().zip(allocate(self.full_total(), &weights)) {
            unit.owed = owed;
        }
        Ok(units)
    }
}

/// Divide `total` in proportion to `weights`, giving leftover cents to the largest remainders.
fn allocate(total: Cents, weights: &[Cents]) -> Vec<Cents> {
    let sum: i128 = weights.iter().map(|w| i128::from(*w)).sum();
    if sum == 0 {
        return vec![0; weights.len()];
    }
    let scaled: Vec<i128> = weights
        .iter()
        .map(|w| i128::from(total) * i128::from(*w))
        .collect();
    let mut shares: Vec<Cents> = scaled.iter().map(|s| (s / sum) as Cents).collect();
    let leftover = total - shares.iter().sum::<Cents>();
    let mut order: Vec<usize> = (0..weights.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(scaled[i] % sum));
    for &i in order.iter().take(leftover as usize) {
        shares[i] += 1;
    }
    shares
}

/// Read the first dollar amount in `text`, such as `$1,234.50`.
pub fn parse_dollars(text: &str) -> Option<Cents> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\s*(\d{1,3}(?:,\d{3})+|\d{1,7})(?:\.(\d{2}))?").unwrap());
    let c = RE.captures(text)?;
    let whole: Cents = c[1].replace(',', "").parse().ok()?;
    let cents: Cents = c.get(2).map_or(Some(0), |m| m.as_str().parse().ok())?;
    Some(whole * 100 + cents)
}

pub fn dollars(c: Cents) -> String {
    format!("${}.{:02}", c / 100, c % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(quantity: u32, price: Cents) -> Line {
        Line {
            quantity,
            name: "x".into(),
            detail: String::new(),
            price,
        }
    }
    fn owed(lines: Vec<Line>, subtotal: Cents, total: Cents) -> Vec<Cents> {
        Receipt {
            lines,
            subtotal,
            total,
            discounts: 0,
        }
        .units()
        .unwrap()
        .iter()
        .map(|u| u.owed)
        .collect()
    }

    #[test]
    fn shares_include_the_item_price_and_sum_to_total() {
        assert_eq!(
            owed(vec![line(1, 1000), line(1, 3000)], 4000, 5000),
            [1250, 3750]
        );
        let odd = owed(vec![line(1, 333), line(1, 333), line(1, 334)], 1000, 1499);
        assert_eq!(odd.iter().sum::<Cents>(), 1499);
    }

    #[test]
    fn quantity_works_for_line_totals_and_unit_prices() {
        assert_eq!(owed(vec![line(2, 1001)], 1001, 1001), [501, 500]);
        assert_eq!(
            owed(vec![line(2, 1000), line(1, 500)], 2500, 2500),
            [1000, 1000, 500]
        );
    }

    #[test]
    fn rejects_items_that_do_not_match_subtotal() {
        let r = Receipt {
            lines: vec![line(1, 860)],
            subtotal: 2050,
            total: 3000,
            discounts: 0,
        };
        assert!(r.units().is_err());
    }

    #[test]
    fn discounts_are_not_shared() {
        let mut r = Receipt {
            lines: vec![line(1, 1000), line(1, 1000)],
            subtotal: 2000,
            total: 1900,
            discounts: 500,
        };
        let owed: Vec<_> = r.units().unwrap().iter().map(|u| u.owed).collect();
        assert_eq!(owed, [1200, 1200]);
        // A discount that was missed leaves a total below the subtotal.
        r.discounts = 0;
        assert!(r.units().is_err());
    }

    #[test]
    fn parses_amounts() {
        assert_eq!(parse_dollars("Total $1,234.50"), Some(123450));
        assert_eq!(parse_dollars("$ 8"), Some(800));
        assert_eq!(parse_dollars("8.60"), None);
    }
}
