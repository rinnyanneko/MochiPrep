-- How risky the template's author calls it: LOW, MEDIUM or HIGH. A label that limits nothing.
-- NULL for a template saved before it, since the owner never said.
ALTER TABLE agent_templates ADD COLUMN risk_level TEXT;
