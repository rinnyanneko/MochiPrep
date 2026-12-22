-- Staged trailing stops. Each stage in force is its own TRAILING_STOP_MARKET row: trailing_stage is
-- its number, 1 to 5, and trailing_size_pct the percent of the position it closes. NULL is an
-- ordinary trailing stop. attached_trailing_stages is JSON on the entry that arms them.
ALTER TABLE orders ADD COLUMN trailing_stage INTEGER;
ALTER TABLE orders ADD COLUMN trailing_size_pct INTEGER;
ALTER TABLE orders ADD COLUMN attached_trailing_stages TEXT;
