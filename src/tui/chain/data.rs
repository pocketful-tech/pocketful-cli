//! Loading a chain: resolve the underlying, then fetch the strikes (same endpoint and token rules as `pf chain`).

use crate::app::App;
use crate::cmd_market::{Expiry, parse_chain};
use crate::error::{Error, Result};
use crate::instruments::{self, Instrument};
use serde_json::json;

/// What to load a chain for.
#[derive(Clone)]
pub(super) enum Target {
    Name(String),
    Inst(Instrument),
}

pub(super) struct ChainData {
    pub label: String,
    pub spot_inst: Instrument,
    pub spot: f64,
    pub expiries: Vec<Expiry>,
    pub lot: u64,
}

/// Fetch the chain (same endpoint and token rules as `pf chain`), no printing.
pub(super) fn fetch(app: &mut App, target: Target) -> Result<ChainData> {
    app.session()?;
    let under = match target {
        Target::Inst(i) => i,
        Target::Name(name) => {
            let p = instruments::parse_symbol(&name);
            if p.exchange.map(|e| e.0) == Some(instruments::MCX) {
                let sym = p.trading_symbol.to_ascii_uppercase();
                let mut futs: Vec<Instrument> =
                    app.search(&sym, "MCX")?.into_iter().filter(|i| i.kind() == "future" && i.symbol.eq_ignore_ascii_case(&sym)).collect();
                futs.sort_by(|x, y| x.expiry.cmp(&y.expiry));
                let f = futs.into_iter().next().ok_or_else(|| Error::not_found(format!("No MCX future for {sym}")))?;
                app.scrip_info(f.exchange, f.token, false).unwrap_or(f)
            } else {
                app.resolve(&name)?
            }
        }
    };
    let dx_name = instruments::derivative_exchange(under.exchange).ok_or_else(|| Error::usage(format!("{} has no option chain", under.id())))?;
    let dx = instruments::parse_exchange(Some(&json!(dx_name))).map(|e| e.0).unwrap_or(instruments::NFO);
    let is_deriv = matches!(under.exchange, instruments::NFO | instruments::BFO);
    let token = if is_deriv { under.underlying_token.unwrap_or(under.token) } else { under.token };
    let spot_inst = if under.exchange == instruments::MCX || !is_deriv {
        under.clone()
    } else {
        let ex = instruments::spot_exchange(under.exchange);
        app.scrip_info(ex, token, false).unwrap_or_else(|_| Instrument { exchange: ex, token, ..under.clone() })
    };
    let spot = app.ltp(&spot_inst).unwrap_or(0.0);
    let d = app.api().post("v1/optionchain/fetchOptionChain", &json!({"exchange": dx_name, "token": token, "num": 100, "price": spot}))?;
    let expiries: Vec<Expiry> = parse_chain(&d, dx).into_iter().filter(|e| !e.strikes.is_empty()).collect();
    if expiries.is_empty() {
        return Err(Error::not_found(format!("No options listed for {}", under.label())));
    }
    let first = expiries.iter().flat_map(|e| e.strikes.iter()).find_map(|r| r.call.as_ref().or(r.put.as_ref())).map(|l| l.inst.clone());
    let mut lot = first.as_ref().map(|i| i.lot_size).unwrap_or(0);
    // Chain rows may omit the lot size: ask the contract details of one leg.
    if lot <= 1
        && let Some(i) = &first
        && let Ok(full) = app.scrip_info(i.exchange, i.token, false)
    {
        lot = full.lot_size;
    }
    Ok(ChainData { label: spot_inst.label(), spot_inst, spot, expiries, lot })
}
