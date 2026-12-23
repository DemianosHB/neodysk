# Monitoring API

`GET /api/v1/monitoring` is a small status payload for **Home Assistant** REST sensors, uptime monitors and dashboards that poll neodysk. It is a contract: `schema_version` is `1`, and the payload only ever changes **additively** — fields are added, never renamed, retyped or removed. A breaking change would raise `schema_version`, so a consumer can pin `1` and stay safe.

This is a separate endpoint from `GET /api/v1/status`, which belongs to the web UI and may change with it. For Prometheus time series use [Metrics and dashboards](Metrics-and-Dashboards) instead.

## Authentication

The admin API key, as `Authorization: Bearer <key>` or `X-Api-Key: <key>` (Settings → System → Access), or a UI session. Without one the answer is `401`. Behind a [URL base](Remote-Access) the path starts with it, for example `/neodysk/api/v1/monitoring`.

**The key has full admin rights.** Only the admin key is accepted outside a UI session; a read-only account works through a browser session, which Home Assistant cannot hold. So the key you give Home Assistant can also change settings and delete files. Keep it in `secrets.yaml` (`!secret`), never in `configuration.yaml`, and send it only over HTTPS or over a network you trust (home LAN, VPN; see [Remote access](Remote-Access)).

With `auth.mode = local`, clients on the local network need no key at all, so the `headers:` block below can go. Do not rely on it: in Docker every container on the same bridge network counts as local (see `auth.local_networks` in the [Settings reference](Settings-Reference)).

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

One paste into `configuration.yaml`. If you already have a `rest:` key, add the list item (from `- resource:` down) to it instead of a second `rest:` key. Replace `neodysk:3000` with the host and port you reach neodysk at (add the URL base to the path if you set one). `secrets.yaml` holds the key:

```yaml
neodysk_bearer: "Bearer <admin api key>"
```

```yaml
rest:
  - resource: http://neodysk:3000/api/v1/monitoring
    scan_interval: 60
    timeout: 10
    # verify_ssl: false   # only for an https address with a self-signed certificate
    headers:
      Authorization: !secret neodysk_bearer
    sensor:
      - name: neodysk version
        unique_id: neodysk_version
        value_template: "{{ value_json.version }}"
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk uptime
        unique_id: neodysk_uptime
        value_template: "{{ value_json.uptime_seconds }}"
        unit_of_measurement: s
        device_class: duration
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk started
        unique_id: neodysk_started
        # Rounded to the minute, so the state does not change on every poll.
        value_template: >-
          {{ (now() - timedelta(seconds=value_json.uptime_seconds))
             .replace(second=0, microsecond=0).isoformat() }}
        device_class: timestamp
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk streams
        unique_id: neodysk_streams
        value_template: "{{ value_json.active_streams }}"
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk queue
        unique_id: neodysk_queue_depth
        value_template: "{{ value_json.queue_depth }}"
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk cache used
        unique_id: neodysk_cache_used
        value_template: "{{ value_json.cache.used_mb }}"
        unit_of_measurement: MB
        device_class: data_size
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk cache pinned
        unique_id: neodysk_cache_pinned
        value_template: "{{ value_json.cache.pinned_mb }}"
        unit_of_measurement: MB
        device_class: data_size
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk cache budget
        unique_id: neodysk_cache_budget
        value_template: "{{ value_json.cache.budget_mb }}"
        unit_of_measurement: MB
        device_class: data_size
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk cache pinned share
        unique_id: neodysk_cache_pinned_share
        # 0 while the disk cache is off (the budget is 0 then).
        value_template: >-
          {% if value_json.cache.budget_mb > 0 -%}
            {{ (value_json.cache.pinned_mb / value_json.cache.budget_mb * 100) | round(1) }}
          {%- else -%}
            0
          {%- endif %}
        unit_of_measurement: "%"
        state_class: measurement
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
      - name: neodysk unhealthy providers
        unique_id: neodysk_unhealthy_providers
        # The names, for a notification; "none" while every provider is healthy.
        value_template: >-
          {{ value_json.providers | rejectattr('healthy') | map(attribute='name') | list
             | join(', ') or 'none' }}
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
    binary_sensor:
      - name: neodysk providers
        unique_id: neodysk_providers_problem
        device_class: problem
        # On when at least one provider is unhealthy.
        value_template: "{{ value_json.providers | rejectattr('healthy') | list | count > 0 }}"
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
```

What the choices mean:

- **`availability`** on every entity: when neodysk is down, or a future `schema_version` 2 answers, the entities show *unavailable* instead of a stale or wrong value that an automation could act on. The payload only ever grows, so version 1 stays readable.
- **`neodysk providers` is a problem sensor.** Home Assistant's convention for `device_class: problem` is that **on means a problem**: it is on while any provider is unhealthy. The `neodysk unhealthy providers` sensor names them (`none` while all are healthy), for a notification. With no provider configured the problem sensor stays off. (This is the inverse of the "all providers healthy" sensor an earlier version of this page showed.)
- **`unique_id`** lets you rename the entities and put them on dashboards from the UI.
- **Sizes are decimal MB**, as in the payload. `neodysk started` is the moment the process started, rounded to the minute; it moves forward after a restart.
- The pinned share is `0` while the disk cache is off.

### One sensor per provider (optional)

Provider names come from your settings, so replace `Provider A` with a name exactly as the payload lists it. Add this under the same `binary_sensor:` list. It is **on while that provider is connected or idle** and off when it is unhealthy or no longer listed:

```yaml
      - name: neodysk provider A
        unique_id: neodysk_provider_a
        device_class: connectivity
        value_template: >-
          {{ value_json.providers | selectattr('name', 'eq', 'Provider A')
             | selectattr('healthy') | list | count > 0 }}
        availability: "{{ value_json is defined and value_json.schema_version | default(0) == 1 }}"
```

### Example automation: a provider stays unhealthy

```yaml
automation:
  - alias: neodysk provider problem
    triggers:
      - trigger: state
        entity_id: binary_sensor.neodysk_providers
        to: "on"
        for: "00:05:00"
    actions:
      - action: notify.notify
        data:
          message: >-
            neodysk: unhealthy provider(s):
            {{ states('sensor.neodysk_unhealthy_providers') }}
```

The configuration was checked with Home Assistant 2026.2.3 (`check_config` passes, and the entities show the expected states and units against a sample payload, and become unavailable on a different `schema_version`). It has not been tried against a running neodysk.

## Writing a Home Assistant integration

neodysk ships no Home Assistant integration. If you write one (for example as a HACS custom component, kept in its own repository), the payload above is the whole contract:

- `custom_components/<domain>/manifest.json` with `iot_class: local_polling`; `aiohttp` comes with Home Assistant, so no extra `requirements`.
- A config flow that asks for the address (with the URL base, if any), the API key and whether to verify TLS. Validate it with one `GET /api/v1/monitoring`: `401` is a wrong key, and a `schema_version` other than `1` is a server this integration does not support.
- One `DataUpdateCoordinator` polling every 60 seconds, so every entity is filled from one request.
- One device per server, with `version` as its software version. The sensors from the example above, and one binary sensor per entry of `providers`, added and removed as providers appear in or leave the payload.
- A `diagnostics.py` that redacts the API key. Never log the key.
- Pin `schema_version == 1` and ignore fields you do not know: the contract only ever adds fields.

## Not included

Per-stream detail, write endpoints, a Home Assistant integration (the outline above is a guide, not shipped) and a read-only monitoring key: the only key that works is the admin key, see [Authentication](#authentication). The field-by-field schema is also in `GET /api/v1/openapi.json`.
