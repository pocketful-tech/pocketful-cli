//! Command-line surface (clap derive).

use clap::{Args, Parser, Subcommand, ValueEnum};

const AFTER: &str = "\
Writes (orders, GTT, cancel, exit, convert, watchlist edits) ask for confirmation on a terminal.
In scripts pass --yes to send, or --dry-run to print the exact request without sending.

Symbols: RELIANCE, NSE:RELIANCE, BSE:TCS, NIFTY (index), NFO:NIFTY26JAN24000CE, NSE:#2885 (by token).
Docs: pf help <command>, or the README.";

#[derive(Parser)]
#[command(name = "pf", bin_name = "pf", version, about = "Pocketful from the terminal: portfolio, orders, GTT, option chains, history and live streams.", after_help = AFTER, propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub g: GlobalArgs,
    /// No command on a terminal opens the full-screen terminal (`pf tui`).
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

#[derive(Args, Clone)]
pub struct GlobalArgs {
    /// Machine-readable JSON on stdout (errors as {"ok":false,"error":{...}})
    #[arg(long, global = true)]
    pub json: bool,
    /// Profile (account) to use
    #[arg(short = 'P', long, global = true, env = "POCKETFUL_PROFILE", value_name = "NAME")]
    pub profile: Option<String>,
    /// Send writes without asking (required for writes when not on a terminal)
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
    /// Print the exact request a write would send, and send nothing
    #[arg(long, global = true)]
    pub dry_run: bool,
    /// Trace HTTP / websocket calls on stderr (tokens redacted)
    #[arg(long, global = true, env = "POCKETFUL_DEBUG", value_parser = clap::builder::FalseyValueParser::new())]
    pub debug: bool,
    /// Only data on stdout; no notices
    #[arg(short, long, global = true)]
    pub quiet: bool,
    /// Disable colours (also NO_COLOR)
    #[arg(long, global = true)]
    pub no_color: bool,
    /// HTTP timeout in seconds
    #[arg(long, global = true, default_value_t = 20, value_name = "SECS")]
    pub timeout: u64,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Sign in (password + MPIN, email OTP, QR code from the Pocketful app, or a token)
    Login(LoginArgs),
    /// Sign out and forget the token
    Logout,
    /// Show the signed-in account and check the session
    Whoami,
    /// Manage profiles (several accounts side by side)
    #[command(subcommand)]
    Profile(ProfileCmd),
    /// Show or change settings
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Check the config folder, API reachability, session and market feed
    Doctor,

    /// Available margin, used margin and balances
    Funds,
    /// Demat holdings with P&L
    Holdings(HoldingsArgs),
    /// Open and closed positions with MTM
    Positions(PositionsArgs),
    /// One-screen account summary: funds, holdings, positions
    Summary,
    /// Order book (pending and completed)
    Orders(OrdersArgs),
    /// One order in detail
    Order { id: String },
    /// Executed orders (fills) today
    Trades,

    /// Buy: pf buy RELIANCE 10 [--price 2500] [--product MIS] [--sl 2450 [--target 2600]]
    Buy(OrderArgs),
    /// Sell: pf sell RELIANCE 10 [--price 2600]
    Sell(OrderArgs),
    /// Margin and charges for an order, without placing it
    Margin(MarginArgs),
    /// Modify a working order
    Modify(ModifyArgs),
    /// Cancel working orders (or exit bracket / cover orders)
    Cancel(CancelArgs),
    /// Square off open positions
    Exit(ExitArgs),
    /// Convert a position's product (MIS <-> CNC / NRML)
    Convert(ConvertArgs),
    /// Good-till-triggered orders
    #[command(subcommand)]
    Gtt(GttCmd),
    /// Price alerts (read-only list)
    Alerts,
    /// IPOs: open, upcoming, closed and listed issues, or your applications (read-only)
    Ipo(IpoArgs),

    /// Search instruments
    Search(SearchArgs),
    /// Contract details: lot, tick, freeze, price band, surveillance
    Instrument { symbol: String },
    /// Last traded price
    Ltp {
        #[arg(required = true)]
        symbols: Vec<String>,
    },
    /// Full quote (OHLC, volume, bid/ask, OI) from the live feed
    Quote {
        #[arg(required = true)]
        symbols: Vec<String>,
    },
    /// Market depth (5 levels)
    Depth { symbol: String },
    /// Historical candles
    History(HistoryArgs),
    /// Option chain with live greeks
    Chain(ChainArgs),
    /// Market session status per exchange (open / AMO / holiday)
    Market,
    /// Live ticker for a few symbols (NDJSON with --json)
    Watch(WatchArgs),
    /// Raw NDJSON streams: ticks or your order / trade / position updates
    #[command(subcommand)]
    Stream(StreamCmd),
    /// Watchlists
    #[command(subcommand, alias = "wl")]
    Watchlist(WatchlistCmd),

    /// Raw API call: pf api GET v1/info/session, pf api POST v1/orderapis/pendingOrder --body '{"clientId":"@me","type":"pending"}'
    Api(ApiArgs),
    /// Shell completions: pf completion bash|zsh|fish|powershell|elvish
    Completion { shell: clap_complete::Shell },
    /// Full-screen trading terminal: watchlist, charts, option chain, portfolio and orders (also: bare `pf`)
    Tui,
}

#[derive(Args)]
pub struct LoginArgs {
    /// Client id or registered email
    #[arg(long)]
    pub id: Option<String>,
    /// Scan a QR code with the Pocketful app (no password typed here)
    #[arg(long, conflicts_with_all = ["otp", "token_stdin", "from_env"])]
    pub qr: bool,
    /// Email OTP instead of a password
    #[arg(long)]
    pub otp: bool,
    /// Read an existing auth token from stdin (needs --id <client id>)
    #[arg(long)]
    pub token_stdin: bool,
    /// Non-interactive: POCKETFUL_ID, POCKETFUL_PASSWORD, POCKETFUL_MPIN
    #[arg(long)]
    pub from_env: bool,
    /// Email a password-reset link
    #[arg(long, conflicts_with_all = ["forgot_mpin", "unblock"])]
    pub forgot_password: bool,
    /// Reset the MPIN (verifies your PAN; set a new MPIN at the next login)
    #[arg(long)]
    pub forgot_mpin: bool,
    /// Unblock an account after too many attempts
    #[arg(long)]
    pub unblock: bool,
    /// Make this profile read-only (it will refuse every write)
    #[arg(long)]
    pub read_only: bool,
}

#[derive(Subcommand)]
pub enum ProfileCmd {
    /// List profiles
    #[command(alias = "ls")]
    List,
    /// Switch the default profile
    Use { name: String },
    /// Change a profile's options
    Set {
        name: String,
        /// Refuse every write from this profile
        #[arg(long)]
        read_only: Option<bool>,
    },
    /// Delete a profile and its token
    #[command(alias = "rm")]
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum ConfigCmd {
    /// Print settings and paths
    Show,
    /// Print the config file path
    Path,
    /// Set api-base | feed-host | qr-url | confirm-above (empty value resets)
    Set { key: String, value: String },
}

#[derive(Args)]
pub struct HoldingsArgs {
    /// Sort by
    #[arg(long, value_enum, default_value_t = HoldingSort::Value)]
    pub sort: HoldingSort,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq)]
pub enum HoldingSort {
    Name,
    Value,
    Pnl,
    Day,
    Pct,
}

#[derive(Args)]
pub struct PositionsArgs {
    /// Only open positions
    #[arg(long, conflicts_with = "closed")]
    pub open: bool,
    /// Only closed positions
    #[arg(long)]
    pub closed: bool,
    /// Live MTM from the feed (refreshes until Ctrl+C)
    #[arg(long)]
    pub live: bool,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum IpoStatus {
    Open,
    Upcoming,
    Closed,
    Listed,
}

#[derive(Args)]
pub struct IpoArgs {
    /// Only issues in this state (default: all)
    #[arg(long, value_enum, conflicts_with = "apps")]
    pub status: Option<IpoStatus>,
    /// Show your IPO applications instead of the issue list
    #[arg(long)]
    pub apps: bool,
}

#[derive(Args)]
pub struct OrdersArgs {
    /// Only working orders
    #[arg(long, conflicts_with = "done")]
    pub open: bool,
    /// Only completed / rejected / cancelled
    #[arg(long)]
    pub done: bool,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Product {
    Cnc,
    Nrml,
    Mis,
    Mtf,
}
impl Product {
    pub fn as_str(self) -> &'static str {
        match self {
            Product::Cnc => "CNC",
            Product::Nrml => "NRML",
            Product::Mis => "MIS",
            Product::Mtf => "MTF",
        }
    }
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum AmoMode {
    /// Decide from the exchange session (default)
    Auto,
    /// Always send as AMO
    Yes,
    /// Never send as AMO
    No,
}

#[derive(Args)]
pub struct OrderArgs {
    pub symbol: String,
    /// Quantity in shares / units (F&O: a multiple of the lot size; see --lots)
    pub qty: f64,
    /// Treat the quantity as a number of lots
    #[arg(long)]
    pub lots: bool,
    /// Limit price (omit for a market order)
    #[arg(short, long)]
    pub price: Option<f64>,
    /// Trigger price (stop-loss order; with --price it is SL, without it SL-M)
    #[arg(short, long)]
    pub trigger: Option<f64>,
    /// Product. Default: CNC on NSE/BSE, NRML on F&O / MCX
    #[arg(long, value_enum)]
    pub product: Option<Product>,
    /// Intraday (same as --product mis)
    #[arg(long, conflicts_with = "product")]
    pub mis: bool,
    /// Immediate-or-cancel validity
    #[arg(long)]
    pub ioc: bool,
    /// Stop loss price: makes a cover order (MIS), or a bracket order with --target
    #[arg(long)]
    pub sl: Option<f64>,
    /// Target price (bracket order, needs --sl and --price)
    #[arg(long, requires = "sl")]
    pub target: Option<f64>,
    /// Iceberg order (split into legs)
    #[arg(long)]
    pub iceberg: bool,
    /// Iceberg legs (default: the minimum for the freeze limit)
    #[arg(long, requires = "iceberg")]
    pub legs: Option<u64>,
    /// Disclosed quantity
    #[arg(long)]
    pub disclosed: Option<f64>,
    /// After-market order routing
    #[arg(long, value_enum, default_value_t = AmoMode::Auto)]
    pub amo: AmoMode,
    /// Follow the order on the live feed until it is filled, rejected or cancelled
    #[arg(short, long)]
    pub wait: bool,
    /// Skip the margin / charges preview
    #[arg(long)]
    pub no_preview: bool,
}

#[derive(Args)]
pub struct MarginArgs {
    pub symbol: String,
    pub qty: f64,
    #[arg(long, value_enum, default_value_t = SideArg::Buy)]
    pub side: SideArg,
    #[arg(short, long)]
    pub price: Option<f64>,
    #[arg(long, value_enum)]
    pub product: Option<Product>,
    #[arg(long)]
    pub lots: bool,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq)]
pub enum SideArg {
    Buy,
    Sell,
}

#[derive(Args)]
pub struct ModifyArgs {
    pub id: String,
    #[arg(long)]
    pub qty: Option<f64>,
    #[arg(short, long)]
    pub price: Option<f64>,
    #[arg(short, long)]
    pub trigger: Option<f64>,
    /// Switch to a market order
    #[arg(long, conflicts_with = "price")]
    pub market: bool,
    /// New stop loss (cover / bracket)
    #[arg(long)]
    pub sl: Option<f64>,
    /// New target (bracket)
    #[arg(long)]
    pub target: Option<f64>,
    #[arg(long)]
    pub ioc: bool,
}

#[derive(Args)]
pub struct CancelArgs {
    /// Order ids
    #[arg(required_unless_present = "all")]
    pub ids: Vec<String>,
    /// Every working order
    #[arg(long)]
    pub all: bool,
}

#[derive(Args)]
pub struct ExitArgs {
    /// Symbols to square off (default with --all: every open position)
    pub symbols: Vec<String>,
    #[arg(long)]
    pub all: bool,
    /// Only this product
    #[arg(long, value_enum)]
    pub product: Option<Product>,
}

#[derive(Args)]
pub struct ConvertArgs {
    pub symbol: String,
    /// Target product (default: MIS -> CNC / NRML, otherwise -> MIS)
    #[arg(long, value_enum)]
    pub to: Option<Product>,
    /// Current product, when the symbol has several positions
    #[arg(long, value_enum)]
    pub from: Option<Product>,
    /// Units to convert (default: all)
    #[arg(long)]
    pub qty: Option<f64>,
}

#[derive(Subcommand)]
pub enum GttCmd {
    /// List GTT orders
    #[command(alias = "ls")]
    List,
    /// Create: pf gtt create RELIANCE 10 --trigger 2400 --price 2395 [--sell [--sl-trigger 2200 --sl-price 2195]]
    Create(GttArgs),
    /// Modify trigger / price / quantity of a GTT
    Modify {
        id: String,
        #[arg(long)]
        qty: Option<f64>,
        #[arg(short, long)]
        trigger: Option<f64>,
        #[arg(short, long)]
        price: Option<f64>,
        #[arg(long)]
        sl_trigger: Option<f64>,
        #[arg(long)]
        sl_price: Option<f64>,
    },
    /// Cancel a GTT
    Cancel { id: String },
}

#[derive(Args)]
pub struct GttArgs {
    pub symbol: String,
    pub qty: f64,
    #[arg(short, long)]
    pub trigger: f64,
    /// Limit price of the order placed when triggered (default: the trigger)
    #[arg(short, long)]
    pub price: Option<f64>,
    /// Sell instead of buy
    #[arg(long)]
    pub sell: bool,
    /// Stop-loss trigger (OCO: target + stop loss, SELL only)
    #[arg(long, requires = "sell")]
    pub sl_trigger: Option<f64>,
    #[arg(long, requires = "sl_trigger")]
    pub sl_price: Option<f64>,
}

#[derive(Args)]
pub struct SearchArgs {
    #[arg(required = true, num_args = 1..)]
    pub text: Vec<String>,
    /// Exchanges (comma separated): NSE,BSE,NFO,BFO,MCX,CDS
    #[arg(short, long)]
    pub exchange: Option<String>,
    #[arg(short = 'n', long, default_value_t = 20)]
    pub limit: usize,
}

#[derive(Args)]
pub struct HistoryArgs {
    pub symbol: String,
    /// 1m 2m 3m 5m 10m 15m 30m 45m 1h 2h 3h 4h 1d 1w 1M
    #[arg(short, long, default_value = "1d")]
    pub interval: String,
    /// Start: 2026-01-01, "2026-01-01 09:15", -30d, yesterday
    #[arg(long)]
    pub from: Option<String>,
    /// End (default now)
    #[arg(long)]
    pub to: Option<String>,
    /// Days back from --to (default: 4 for minute intervals, 60 for hours, 365 for 1d, 3 years for 1w, 10 years for 1M)
    #[arg(long, conflicts_with = "from")]
    pub days: Option<f64>,
    /// CSV output
    #[arg(long)]
    pub csv: bool,
    /// Only the last N candles
    #[arg(short = 'n', long)]
    pub last: Option<usize>,
}

#[derive(Args)]
pub struct ChainArgs {
    /// Underlying: NIFTY, BANKNIFTY, SENSEX, RELIANCE, MCX:CRUDEOIL ...
    pub underlying: String,
    /// Expiry (YYYY-MM-DD, 02SEP25, or the number from the list; default nearest)
    #[arg(short, long)]
    pub expiry: Option<String>,
    /// Strikes on each side of the ATM
    #[arg(short, long, default_value_t = 10)]
    pub strikes: usize,
    /// Add live greeks / IV / OI (from the feed)
    #[arg(short, long)]
    pub greeks: bool,
    /// Keep refreshing (implies --greeks)
    #[arg(short, long)]
    pub watch: bool,
    /// List expiries only
    #[arg(long)]
    pub expiries: bool,
}

#[derive(Args)]
pub struct WatchArgs {
    #[arg(required = true)]
    pub symbols: Vec<String>,
    /// Stop after N seconds
    #[arg(long)]
    pub duration: Option<u64>,
}

#[derive(Subcommand)]
pub enum StreamCmd {
    /// Tick stream for symbols
    Ticks {
        #[arg(required = true)]
        symbols: Vec<String>,
        /// compact | full | depth | greeks
        #[arg(short, long, default_value = "full")]
        mode: String,
        #[arg(long)]
        duration: Option<u64>,
    },
    /// Your order / trade / position updates
    Orders {
        #[arg(long)]
        duration: Option<u64>,
    },
}

#[derive(Subcommand)]
pub enum WatchlistCmd {
    /// All watchlists
    #[command(alias = "ls")]
    List,
    /// Instruments of one watchlist with prices
    Show { name: String },
    /// Create a watchlist (max 20 characters)
    Create { name: String },
    /// Rename a watchlist
    Rename { name: String, new_name: String },
    /// Delete a watchlist
    #[command(alias = "rm")]
    Delete { name: String },
    /// Add symbols
    Add {
        name: String,
        #[arg(required = true)]
        symbols: Vec<String>,
    },
    /// Remove symbols
    Remove {
        name: String,
        #[arg(required = true)]
        symbols: Vec<String>,
    },
}

#[derive(Args)]
pub struct ApiArgs {
    /// GET | POST | PUT | DELETE
    pub method: String,
    /// Path relative to the API base, e.g. v1/info/session (full URLs are refused)
    pub path: String,
    /// Query parameter k=v (repeatable)
    #[arg(short = 'Q', long = "query", value_name = "K=V")]
    pub query: Vec<String>,
    /// JSON body, @file, or - for stdin. "@me" anywhere in strings is replaced with your client id
    #[arg(short, long)]
    pub body: Option<String>,
    /// Print the whole envelope, not just `data`
    #[arg(long)]
    pub raw: bool,
}
