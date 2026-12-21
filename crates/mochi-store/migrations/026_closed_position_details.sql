-- What the closed-positions list shows beside the result. NULL is what the exchange did not report.
-- side is LONG or SHORT, size is in the exchange's contracts, fees_paid and funding_paid are
-- positive when paid.
ALTER TABLE exchange_position_history ADD COLUMN symbol TEXT;
ALTER TABLE exchange_position_history ADD COLUMN side TEXT;
ALTER TABLE exchange_position_history ADD COLUMN size TEXT;
ALTER TABLE exchange_position_history ADD COLUMN entry_price TEXT;
ALTER TABLE exchange_position_history ADD COLUMN exit_price TEXT;
ALTER TABLE exchange_position_history ADD COLUMN gross_pnl TEXT;
ALTER TABLE exchange_position_history ADD COLUMN fees_paid TEXT;
ALTER TABLE exchange_position_history ADD COLUMN funding_paid TEXT;
CREATE INDEX idx_exchange_position_history_closed
  ON exchange_position_history(account_id, closed_at);

-- Whether the recorded history has been read again for those columns. Not done here: the exchange
-- plugin that reports them can be updated later than MochiPrep, and a reread before that finds
-- nothing new.
ALTER TABLE exchange_history_cursor ADD COLUMN details_read INTEGER NOT NULL DEFAULT 0;
