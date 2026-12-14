# Monitoring API

`GET /api/v1/monitoring` is a small status payload for **Home Assistant** REST sensors, uptime monitors and dashboards that poll neodysk. It is a contract: `schema_version` is `1`, and the payload only ever changes **additively** — fields are added, never renamed, retyped or removed. A breaking change would raise `schema_version`, so a consumer can pin `1` and stay safe.

This is a separate endpoint from `GET /api/v1/status`, which belongs to the web UI and may change with it. For Prometheus time series use [Metrics and dashboards](Metrics-and-Dashboards) instead.

## Authentication

The admin API key, as `Authorization: Bearer <key>` or `X-Api-Key: <key>` (Settings → Automation), or a UI session. Without one the answer is `401`. Treat the key like a password. Behind a [URL base](Remote-Access) the path starts with it, for example `/neodysk/api/v1/monitoring`.

## Payload (`schema_version` 1)

```json
{
  "schema_version": 1,
  "version": "2.0.0",
  "uptime_seconds": 86400,
  "active_streams": 2,
  "queue_depth": 0,
  "cache": { "used_mb": 12480, "pinned_mb": 3200, "budget_mb": 20000 },
  "providers": [
    { "name": "Provider A", "healthy": true },
    { "name": "Provider B", "healthy": false }
  ]
}
```

| Field | Type | Meaning |
|---|---|---|
| `schema_version` | integer | Always `1` for this payload. Pin it. |
| `version` | string | The product version. |
| `uptime_seconds` | integer | Seconds since this process started; resets on a restart. |
| `active_streams` | integer | File reads open right now (players, media servers, file downloads). |
| `queue_depth` | integer | Jobs waiting for or in the import queue. |
| `cache.used_mb` | integer | Disk cache in use, pinned files included. |
| `cache.pinned_mb` | integer | Of that, held by [pinned](Everyday-Usage) files. |
| `cache.budget_mb` | integer | What pinned files may hold: `performance.pin_cache_gb`, or the whole disk cache while that is `0` (no separate limit). |
| `providers[].name` | string | The provider's name from the settings; every enabled provider is listed. |
| `providers[].healthy` | boolean | `false` while connects fail, the login is refused or the circuit breaker paused the provider; `true` when connected or idle with nothing that needed a connection yet. |

All sizes are **decimal megabytes** (1 MB = 1,000,000 bytes), rounded down. The three `cache` values are `0` while the disk cache is off. The payload carries no keys, hosts or internal ids.

## Home Assistant example

```yaml
rest:
  - resource: http://neodysk:3000/api/v1/monitoring
    scan_interval: 60
    headers:
      Authorization: !secret neodysk_bearer   # "Bearer <admin api key>"
    sensor:
      - name: neodysk queue
        value_template: "{{ value_json.queue_depth }}"
      - name: neodysk streams
        value_template: "{{ value_json.active_streams }}"
      - name: neodysk pinned cache
        value_template: "{{ value_json.cache.pinned_mb }}"
        unit_of_measurement: MB
    binary_sensor:
      - name: neodysk providers healthy
        value_template: >-
          {{ value_json.schema_version == 1
             and value_json.providers | rejectattr('healthy') | list | count == 0 }}
```

The last template turns off if the payload version ever changes, so a future `schema_version` 2 cannot silently feed wrong values into your automations.

## Not included

Per-stream detail, write endpoints and a HACS integration. The field-by-field schema is also in `GET /api/v1/openapi.json`.
