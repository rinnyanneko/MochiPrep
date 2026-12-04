-- The main account an exchange sub-account belongs to (master_uid, as the exchange reports it)
-- and the name the owner gives a group of accounts (group_label). Both only sort accounts in the
-- UI; neither is ever read to decide what an account may do. NULL on paper accounts.
ALTER TABLE accounts ADD COLUMN master_uid TEXT;
ALTER TABLE accounts ADD COLUMN group_label TEXT;
