pub const VALID: &str = r#"
data_dir = "."

[[accounts]]
exchange_id = "binance"
account_id = "primary"
rest_endpoint = "http://127.0.0.1:1"
api_key_env = "GRID_TEST_KEY"
api_secret_env = "GRID_TEST_SECRET"
request_timeout_ms = 2000
book_max_age_ms = 5000

[[strategies]]
strategy_id = "btc"
exchange_id = "binance"
account_id = "primary"
base_asset = "BTC"
quote_asset = "USDT"
market = "spot"
enabled = true
client_order_prefix = "btc-"
lower_price = "100"
upper_price = "200"
grid_count = 10
grid_mode = "arithmetic"
grid_quote_amount = "10"
initial_buy_levels = 2
sell_ratio = "0.99"
strategy_budget = "100"
"#;
