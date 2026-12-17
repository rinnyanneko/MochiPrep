-- Saved replay bars and their coverage belong to an exchange: one symbol can be another asset on
-- another exchange. Everything saved before this was OKX's.
CREATE TABLE replay_bars_new (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  ts INTEGER NOT NULL,
  open REAL NOT NULL,
  high REAL NOT NULL,
  low REAL NOT NULL,
  close REAL NOT NULL,
  volume REAL NOT NULL,
  PRIMARY KEY (exchange, symbol, ts)
) WITHOUT ROWID;
INSERT INTO replay_bars_new (exchange, symbol, ts, open, high, low, close, volume)
  SELECT 'okx', symbol, ts, open, high, low, close, volume FROM replay_bars;
DROP TABLE replay_bars;
ALTER TABLE replay_bars_new RENAME TO replay_bars;

CREATE TABLE replay_coverage_new (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  start INTEGER NOT NULL,
  end INTEGER NOT NULL,
  PRIMARY KEY (exchange, symbol, start)
) WITHOUT ROWID;
INSERT INTO replay_coverage_new (exchange, symbol, start, end)
  SELECT 'okx', symbol, start, end FROM replay_coverage;
DROP TABLE replay_coverage;
ALTER TABLE replay_coverage_new RENAME TO replay_coverage;
