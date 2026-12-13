//! Turning a receipt email into a [`Receipt`] without any AI.

use std::sync::LazyLock;

use anyhow::{Context, Result};
use ego_tree::iter::Edge;
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};

use crate::order::{Cents, Line, Receipt, parse_dollars};

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

/// Visible text fragments, trimmed, with bullets and blanks removed.
fn fragments(el: ElementRef) -> Vec<String> {
    // Layout tables hold whole emails in one cell. Nothing we need is in a cell that big, and
    // reading each one fully would let deeply nested tables stall the bot.
    el.descendants()
        .take(500)
        .filter_map(|n| n.value().as_text())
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

/// An amount taken off the bill, such as `- $5.00`.
fn discount(text: &str) -> Option<Cents> {
    text.starts_with(['-', '−', '–', '('])
        .then(|| parse_dollars(text))?
}

/// GrubHub's layout: item rows are `quantity | name + options | price`, and amounts are
/// `label | price`.
pub fn parse_grubhub(html: &str) -> Result<Receipt> {
    let doc = Html::parse_document(html);
    let mut lines = Vec::new();
    let (mut subtotal, mut total, mut discounts) = (None, None, 0);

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
            } else if subtotal.is_some() && total.is_none() {
                discounts += rest
                    .iter()
                    .find_map(|c| discount(&fragments(*c).join(" ")))
                    .unwrap_or(0);
            }
        }
    }

    Ok(Receipt {
        lines,
        subtotal: subtotal.context("no \"Items subtotal\" row")?,
        total: total.context("no \"Total charge\" row")?,
        discounts,
    })
}

/// Visible text, one fragment per line.
fn text(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let mut lines = Vec::new();
    // One pass, counting the hidden elements we're inside: checking every ancestor of every
    // fragment would let a deeply nested email stall the bot.
    let mut hidden = 0;
    for edge in doc.root_element().traverse() {
        let (node, opening) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        match node.value() {
            Node::Element(e) if matches!(e.name(), "style" | "script" | "head" | "title") => {
                if opening {
                    hidden += 1;
                } else {
                    hidden -= 1;
                }
            }
            Node::Text(t) if opening && hidden == 0 => {
                let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !t.is_empty() {
                    lines.push(t);
                }
            }
            _ => {}
        }
    }
    lines
}

#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    Receipt,
    /// Has a price and a total, but no subtotal to check the items against.
    Unclear,
    /// A cancellation. GrubHub includes the whole receipt in these.
    Canceled,
    /// A scheduled order that isn't confirmed yet. The same receipt comes again once it is.
    Scheduled,
    /// A status update or advert.
    Other,
}

pub fn classify(html: &str) -> Kind {
    static CANCELED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"cancell?ed your (scheduled )?order|order from .{1,80} has been cancell?ed")
            .unwrap()
    });
    let t = text(html).join(" ").to_lowercase();
    if !t.contains('$') {
        Kind::Other
    } else if CANCELED.is_match(&t) {
        Kind::Canceled
    } else if t.contains("is scheduled for delivery on") {
        Kind::Scheduled
    } else if t.contains("subtotal") {
        Kind::Receipt
    } else if t.contains("total") {
        Kind::Unclear
    } else {
        Kind::Other
    }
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
        assert_eq!((r.subtotal, r.total, r.discounts), (2960, 3622, 500));
        let units = r.units().unwrap();
        assert_eq!(units.len(), 3);
        assert_eq!(units.iter().map(|u| u.owed).sum::<i64>(), 4122);
    }

    #[test]
    fn tells_receipts_from_other_mail() {
        assert_eq!(classify(SAMPLE), Kind::Receipt);
        assert_eq!(classify("<p>Total: $12.00</p>"), Kind::Unclear);
        for other in [
            "<p>Your order is on its way! Save $5 next time</p>",
            "<style>/* subtotal $ */</style><p>Hello</p>",
        ] {
            assert_eq!(classify(other), Kind::Other);
        }
    }

    #[test]
    fn canceled_and_scheduled_orders_are_not_receipts() {
        let with =
            |intro: &str| classify(&SAMPLE.replace("<p>Hi Pat, thanks for your order!</p>", intro));
        for canceled in [
            "We've cancelled your order <b>#12345</b> with <b>Cafe</b> scheduled for <b>Monday</b>",
            "You've successfully canceled your Scheduled Order.",
            "Unfortunately, your order from Cafe has been canceled.",
        ] {
            assert_eq!(with(canceled), Kind::Canceled);
        }
        let scheduled =
            "Your order <b>#12345</b> is scheduled for delivery on <b>Sunday, July 27,</b>";
        assert_eq!(with(scheduled), Kind::Scheduled);
        // The confirmation that follows a scheduled order.
        let confirmed =
            "Your food should arrive between <b>8:30pm – 8:40pm on Sunday, July 27.</b>";
        assert_eq!(with(confirmed), Kind::Receipt);
    }

    #[test]
    fn deep_nesting_does_not_stall() {
        let html = "<b>$<i>".repeat(60_000);
        let start = std::time::Instant::now();
        assert_eq!(classify(&html), Kind::Other);
        assert!(parse_grubhub(&"<table><tr><td>1".repeat(15_000)).is_err());
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    #[test]
    fn redacts_contact_details_but_keeps_items() {
        let t = redacted_text(SAMPLE);
        for private in ["555", "Example Street", "02139", "pat@", "Hi Pat"] {
            assert!(!t.contains(private), "{private} leaked:\n{t}");
        }
        for kept in ["Rogan Josh", "Lamb Vindaloo", "$36.22"] {
            assert!(t.contains(kept), "{kept} missing:\n{t}");
        }
    }
}
