# Concept2 VictoriaMetrics Exporter

Export your Concept2 workout data to VictoriaMetrics.

## Configuration

The exporter reads the following environment variables:

| Variable | Required | Default | Description |
|----------|----------|---------|-------------|
| `CONCEPT2_API_TOKEN` | Yes | - | API token from concept2.com |
| `CONCEPT2_VM_URL` | Yes* | - | VictoriaMetrics URL (e.g., `http://localhost:8428`) |
| `CONCEPT2_STATE_FILE` | No | `/data/state.json` | Path to store sync state |
| `CONCEPT2_LOG_LEVEL` | No | `INFO` | Log level (DEBUG, INFO, WARN, ERROR) |

*Required if VictoriaMetrics export is desired.

## Running

```bash
# Build
cargo build --release

# Run
./target/release/concept2-influxdb
```

Or with Docker:

```bash
docker build -t concept2-influxdb .
docker run -d --name concept2-influxdb \
  -e CONCEPT2_API_TOKEN=xxx \
  -e CONCEPT2_VM_URL=http://victoriametrics:8428 \
  concept2-influxdb
```

## Data Mapped

Workouts are written to VictoriaMetrics via the vmimport API (`POST /api/v1/import`). Each InfluxDB field becomes a separate metric, with tags as labels:

- **Metrics**: `workouts_distance_meters`, `workouts_duration_seconds`, `workouts_calories`, `workouts_stroke_rate_avg`, `workouts_heart_rate_avg`, `workouts_rest_distance`, `workouts_rest_time`
- **Labels**: `workout_id`, `username`, `machine_type`, `workout_type`, `date`
- **Timestamp**: workout date (milliseconds)

VictoriaMetrics accepts InfluxDB line protocol but your running instance has no InfluxDB listener configured; this exporter uses the vmimport JSON format instead. Query data with PromQL/MetricsQL.

## Grafana Integration

![Grafana Dashboard](./grafana1.png)
![Grafana Dashboard](./grafana2.png)