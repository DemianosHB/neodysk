-- `label`: what a direct-play read streamed, as its play link named it. NULL for reads
-- that have no better name than `path`.
ALTER TABLE sessions ADD COLUMN label TEXT;
-- Direct-play history: the newest reads of one delivery.
CREATE INDEX sessions_delivery ON sessions (delivery, closed_at);
