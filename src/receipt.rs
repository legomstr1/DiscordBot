//! Turning a receipt email into a [`Receipt`] without any AI.

use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};

use crate::order::{Cents, Line, Receipt, parse_dollars};

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

/// Visible text fragments, trimmed, with bullets and blanks removed.
fn fragments(el: ElementRef) -> Vec<String> {
    el.text()
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .map(|t| {
            t.trim_matches(|c: char| c.is_whitespace() || c == '•')
                .to_owned()
        })
        .filter(|t| !t.is_empty())
        .collect()
}

fn cells(row: ElementRef) -> Vec<ElementRef> {
    row.children()
        .filter_map(ElementRef::wrap)
        .filter(|e| e.value().name() == "td")
        .collect()
}

/// GrubHub's layout: item rows are `quantity | name + options | price`, and amounts are
/// `label | price`.
pub fn parse_grubhub(html: &str) -> Result<Receipt> {
    let doc = Html::parse_document(html);
    let mut lines = Vec::new();
    let (mut subtotal, mut total) = (None, None);

    for row in doc.select(&selector("tr")) {
        let cells = cells(row);
        if let [qty, name, rest @ ..] = cells.as_slice()
            && let Ok(quantity) = fragments(*qty).join("").parse::<u32>()
            && let Some(price) = rest
                .iter()
                .find_map(|c| parse_dollars(&fragments(*c).join(" ")))
        {
            let mut words = fragments(*name).into_iter();
            if let Some(name) = words.next() {
                let detail = words.collect::<Vec<_>>().join(", ");
                lines.push(Line {
                    quantity,
                    name,
                    detail,
                    price,
                });
            }
        } else if let [label, rest @ ..] = cells.as_slice() {
            let label = fragments(*label).join(" ").to_lowercase();
            let amount = || -> Option<Cents> {
                rest.iter()
                    .find_map(|c| parse_dollars(&fragments(*c).join(" ")))
            };
            if label.starts_with("items subtotal") {
                subtotal = subtotal.or_else(amount);
            } else if label.starts_with("total charge") {
                total = total.or_else(amount);
            }
        }
    }

    Ok(Receipt {
        lines,
        subtotal: subtotal.context("no \"Items subtotal\" row")?,
        total: total.context("no \"Total charge\" row")?,
    })
}

/// Visible text, one fragment per line.
fn text(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    doc.root_element()
        .descendants()
        .filter_map(|n| match n.value() {
            Node::Text(t) => {
                let hidden = n.ancestors().any(|a| {
                    a.value()
                        .as_element()
                        .is_some_and(|e| matches!(e.name(), "style" | "script" | "head" | "title"))
                });
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                (!hidden && !t.is_empty()).then_some(t)
            }
            _ => None,
        })
        .collect()
}

/// Delivery services also send status updates and adverts; those have no subtotal.
pub fn looks_like_receipt(html: &str) -> bool {
    let t = text(html).join(" ").to_lowercase();
    t.contains("subtotal") && t.contains('$')
}

/// The priced part of the email, with contact details removed, for sending to Gemini.
/// This is best effort: an unusual layout could still leave a name in.
pub fn redacted_text(html: &str) -> String {
    static CONTACT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\S+@\S+\.\S+|https?://\S+|\+?1?[\s.-]?\(?\d{3}\)?[\s.-]\d{3}[\s.-]\d{4}")
            .unwrap()
    });
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^\d+\s.*\b(st|street|ave|avenue|rd|road|dr|drive|ln|lane|blvd|boulevard|ct|court|way|pl|place|ter|terrace|pkwy|hwy|cir|circle)\b|\b[A-Z]{2},?\s+\d{5}(-\d{4})?\b|^(hi|hey|hello|thanks|deliver(ed|y)? to|deliver(y)? address|card|visa|mastercard|amex)\b",
        )
        .unwrap()
    });
    let lines = text(html);
    let Some(first) = lines.iter().position(|l| l.contains('$')) else {
        return String::new();
    };
    let last = lines.iter().rposition(|l| l.contains('$')).unwrap_or(first);
    // Keep a little before the first price, since that's where the first item's name is.
    lines[first.saturating_sub(8)..=last]
        .iter()
        .filter(|l| l.contains('$') || !ADDRESS.is_match(l))
        .map(|l| CONTACT.replace_all(l, "[removed]").into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../tests/fixtures/grubhub_synthetic.html");

    #[test]
    fn parses_sample_receipt() {
        let r = parse_grubhub(SAMPLE).unwrap();
        assert_eq!(r.lines.len(), 2);
        assert_eq!(r.lines[0].name, "Rogan Josh");
        assert_eq!(r.lines[0].detail, "Mild, Extra rice");
        assert_eq!(r.lines[1].quantity, 2);
        assert_eq!((r.subtotal, r.total), (2960, 4122));
        let units = r.units().unwrap();
        assert_eq!(units.len(), 3);
        assert_eq!(units.iter().map(|u| u.owed).sum::<i64>(), 4122);
    }

    #[test]
    fn tells_receipts_from_other_mail() {
        assert!(looks_like_receipt(SAMPLE));
        assert!(!looks_like_receipt(
            "<p>Your order is on its way! Save $5 next time</p>"
        ));
    }

    #[test]
    fn redacts_contact_details_but_keeps_items() {
        let t = redacted_text(SAMPLE);
        for private in ["555", "Example Street", "02139", "pat@", "Hi Pat"] {
            assert!(!t.contains(private), "{private} leaked:\n{t}");
        }
        for kept in ["Rogan Josh", "Lamb Vindaloo", "$41.22"] {
            assert!(t.contains(kept), "{kept} missing:\n{t}");
        }
    }
}
