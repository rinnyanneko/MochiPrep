-- The exchange whose prices and contracts a paper account trades. NULL means OKX's, as every paper
-- account had before; an exchange account's market is always its own venue's.
ALTER TABLE accounts ADD COLUMN market_exchange TEXT;
