-- Owner's switch: may this agent see its own closed trades and the trading costs in its prompt.
-- Existing agents and templates stay off.
ALTER TABLE agents ADD COLUMN learn_from_trades INTEGER NOT NULL DEFAULT 0;
ALTER TABLE agent_templates ADD COLUMN learn_from_trades INTEGER NOT NULL DEFAULT 0;
