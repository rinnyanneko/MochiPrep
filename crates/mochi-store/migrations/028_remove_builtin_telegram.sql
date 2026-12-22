-- The built-in Telegram notification channel is gone: Telegram is the official integration
-- plugin now. Its saved bot token is deleted rather than left unused on disk, and a sealed copy
-- that no longer opens would otherwise refuse turning the master password off.
DELETE FROM notification_channels WHERE channel = 'telegram';
DELETE FROM sealed_notification_channels WHERE channel = 'telegram';
