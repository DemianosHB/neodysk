-- Never-checked rows (next_health_check IS NULL) sat outside the health-schedule
-- index, so the poll scanned for them. Index the folded value instead: the health
-- query compares COALESCE(next_health_check, 0), where 0 means due immediately.
DROP INDEX IF EXISTS items_next_health_check;
CREATE INDEX items_next_health_check ON items (COALESCE(next_health_check, 0));
