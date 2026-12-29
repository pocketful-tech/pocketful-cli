//! Funds as a grid: rows grouped into Available and Utilised, with Equity and Commodity columns when the
//! API names a segment. The funds API returns a flat list of (name, value); a name such as
//! "Opening Balance (Commodity)" or "SPAN - Equity" is split into a label and a segment, and rows without
//! a segment go in the "All" column. Pure logic, no drawing.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Seg {
    Equity,
    Commodity,
    All,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FundLine {
    pub label: String,
    pub eq: Option<f64>,
    pub com: Option<f64>,
    pub all: Option<f64>,
}

impl FundLine {
    fn new(label: &str) -> FundLine {
        FundLine { label: label.to_string(), eq: None, com: None, all: None }
    }
    fn put(&mut self, seg: Seg, v: f64) {
        match seg {
            Seg::Equity => self.eq = Some(v),
            Seg::Commodity => self.com = Some(v),
            Seg::All => self.all = Some(v),
        }
    }
    pub fn is_pnl(&self) -> bool {
        super::model::is_pnl_key(&self.label)
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct FundsGrid {
    pub available: Vec<FundLine>,
    pub utilised: Vec<FundLine>,
    /// Some row names a segment: show the Equity and Commodity columns.
    pub split: bool,
}

/// A row of the drawn grid.
pub enum GridRow<'a> {
    Head(&'static str),
    Gap,
    Item(&'a FundLine),
}

impl FundsGrid {
    pub fn is_empty(&self) -> bool {
        self.available.is_empty() && self.utilised.is_empty()
    }

    /// Section heads, lines and the gap between sections, in drawing order.
    pub fn rows(&self) -> Vec<GridRow<'_>> {
        let mut out = vec![];
        for (head, lines) in [("Available", &self.available), ("Utilised", &self.utilised)] {
            if lines.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(GridRow::Gap);
            }
            out.push(GridRow::Head(head));
            out.extend(lines.iter().map(GridRow::Item));
        }
        out
    }
}

/// Rows that count against the account (margin, premium, MTM, debits), as opposed to money you can use.
pub fn is_utilised(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    ["margin used", "used margin", "utilis", "utiliz", "debit", "span", "exposure", "premium", "mtm", "m2m", "blocked"].iter().any(|k| l.contains(k))
}

/// Split "Label (Equity)", "Label - Commodity", "Label Equity" or "Commodity Label" into label and segment.
pub fn split_segment(name: &str) -> (String, Seg) {
    let name = name.trim();
    let l = name.to_ascii_lowercase();
    for (word, seg) in [("equity", Seg::Equity), ("commodity", Seg::Commodity), ("mcx", Seg::Commodity)] {
        let tails = [format!("({word})"), format!(" - {word}"), format!(" {word}")];
        for t in &tails {
            if l.ends_with(t.as_str()) && l.len() > t.len() {
                let base = name[..name.len() - t.len()].trim_end();
                if !base.is_empty() {
                    return (base.to_string(), seg);
                }
            }
        }
        if seg == Seg::Commodity && l.starts_with(&format!("{word} ")) && l.len() > word.len() + 1 {
            return (name[word.len() + 1..].trim_start().to_string(), seg);
        }
    }
    (name.to_string(), Seg::All)
}

pub fn grid(rows: &[(String, f64)]) -> FundsGrid {
    let mut g = FundsGrid::default();
    for (name, v) in rows {
        let (label, seg) = split_segment(name);
        // "Margin Used" and friends are judged on the full name: a segment suffix must not change the group.
        let util = is_utilised(name);
        let list = if util { &mut g.utilised } else { &mut g.available };
        if seg != Seg::All {
            g.split = true;
        }
        match list.iter_mut().find(|l| l.label.eq_ignore_ascii_case(&label)) {
            Some(line) => line.put(seg, *v),
            None => {
                let mut line = FundLine::new(&label);
                line.put(seg, *v);
                list.push(line);
            }
        }
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(v: &[(&str, f64)]) -> Vec<(String, f64)> {
        v.iter().map(|(k, n)| (k.to_string(), *n)).collect()
    }

    #[test]
    fn groups_available_and_utilised() {
        let g = grid(&rows(&[("Available Margin", 100.0), ("Margin Used", 20.0), ("Opening Balance", 120.0), ("Realized MTM", -5.0), ("Pay In", 0.0)]));
        let a: Vec<&str> = g.available.iter().map(|l| l.label.as_str()).collect();
        let u: Vec<&str> = g.utilised.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(a, ["Available Margin", "Opening Balance", "Pay In"]);
        assert_eq!(u, ["Margin Used", "Realized MTM"]);
        assert!(!g.split);
        assert_eq!(g.available[0].all, Some(100.0));
        assert!(g.utilised[1].is_pnl());
    }

    #[test]
    fn segments_merge_into_columns() {
        let g = grid(&rows(&[
            ("Opening Balance (Equity)", 10.0),
            ("Opening Balance (Commodity)", 4.0),
            ("SPAN - Commodity", 3.0),
            ("Commodity Collateral", 7.0),
            ("Payin", 1.0),
        ]));
        assert!(g.split);
        let ob = &g.available[0];
        assert_eq!((ob.label.as_str(), ob.eq, ob.com, ob.all), ("Opening Balance", Some(10.0), Some(4.0), None));
        assert_eq!(g.utilised[0].label, "SPAN");
        assert_eq!(g.utilised[0].com, Some(3.0));
        assert_eq!(g.available[1].label, "Collateral");
        assert_eq!(g.available[1].com, Some(7.0));
        assert_eq!(g.available[2].all, Some(1.0));
    }

    #[test]
    fn plain_names_are_not_split() {
        assert_eq!(split_segment("Equity Credit Sell"), ("Equity Credit Sell".to_string(), Seg::All));
        assert_eq!(split_segment("Equity"), ("Equity".to_string(), Seg::All));
        assert_eq!(split_segment("Cash Equity"), ("Cash".to_string(), Seg::Equity));
    }

    #[test]
    fn rows_have_heads_and_a_gap() {
        let g = grid(&rows(&[("Available Margin", 1.0), ("Margin Used", 2.0)]));
        let r = g.rows();
        assert_eq!(r.len(), 5);
        assert!(matches!(r[0], GridRow::Head("Available")) && matches!(r[2], GridRow::Gap) && matches!(r[3], GridRow::Head("Utilised")));
        assert!(grid(&[]).is_empty() && grid(&[]).rows().is_empty());
    }
}
