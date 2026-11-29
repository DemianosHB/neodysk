-- The play content group (`{type}:{id}`) a queued NZB was committed for, so a running
-- stream can find the entry's fallback candidates for a mid-stream release failover (#61).
ALTER TABLE queue ADD COLUMN content_group_key TEXT;
CREATE INDEX queue_content_group ON queue (content_group_key) WHERE content_group_key IS NOT NULL;
-- The completed job keeps the link: the queue row is deleted when the job finishes.
ALTER TABLE history ADD COLUMN content_group_key TEXT;
CREATE INDEX history_content_group ON history (content_group_key) WHERE content_group_key IS NOT NULL;
