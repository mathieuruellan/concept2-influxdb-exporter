use chrono::{DateTime, TimeDelta, Utc};
use log::{debug, error, info};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::fs;
use std::panic;
use std::path::PathBuf;
use std::time::Duration;

// Panic handler for better error reporting in Docker
fn panic_handler(info: &panic::PanicHookInfo) {
    eprintln!("PANIC: {}", info);
    std::process::exit(1);
}

// ============================================================================
// Configuration
// ============================================================================

#[derive(Clone)]
struct Config {
    concept2_api_base: String,
    api_token: String,
    state_file: PathBuf,
    log_level: String,
    vm_url: Option<String>,
}

impl Config {
    fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        let state_file = PathBuf::from(
            std::env::var("CONCEPT2_STATE_FILE").unwrap_or_else(|_| "/data/state.json".to_string()),
        );

        Ok(Config {
            concept2_api_base: "https://log.concept2.com/api".to_string(),
            api_token: std::env::var("CONCEPT2_API_TOKEN")?,
            state_file,
            log_level: std::env::var("CONCEPT2_LOG_LEVEL").unwrap_or_else(|_| "INFO".to_string()),
            vm_url: std::env::var("CONCEPT2_VM_URL").ok(),
        })
    }
}

// ============================================================================
// Types
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SyncState {
    last_synced_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkoutMetrics {
    username: String,
    machine_type: String,
    workout_type: String,
    date: String,
    distance: f64,
    duration: f64,
    calories: f64,
    spm: f64,
    hr: f64,
    rest_distance: f64,
    rest_time: f64,
    timestamp: f64,
}

#[derive(Debug, Deserialize)]
struct ApiResponse<T> {
    data: T,
    meta: Option<ApiMeta>,
}

#[derive(Debug, Deserialize)]
struct ApiMeta {
    pagination: Option<PaginationMeta>,
}

#[derive(Debug, Deserialize)]
struct PaginationMeta {
    current_page: u32,
    total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct UserData {
    id: u64,
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WorkoutResult {
    id: u64,
    #[serde(rename = "type")]
    machine_type: Option<String>,
    workout_type: Option<String>,
    date: Option<String>,
    date_utc: Option<String>,
    distance: Option<f64>,
    time: Option<i64>,
    #[serde(rename = "calories_total")]
    calories: Option<f64>,
    stroke_rate: Option<f64>,
    heart_rate: Option<HeartRateData>,
    rest_distance: Option<f64>,
    rest_time: Option<i64>,
    #[allow(dead_code)]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HeartRateData {
    average: Option<f64>,
}

// ============================================================================
// State Helpers
// ============================================================================

fn load_state(config: &Config) -> SyncState {
    match fs::read_to_string(&config.state_file) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(state) => state,
            Err(_) => SyncState {
                last_synced_at: None,
            },
        },
        Err(_) => SyncState {
            last_synced_at: None,
        },
    }
}

fn save_state(config: &Config, state: &SyncState) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(config.state_file.parent().unwrap())?;
    let json = serde_json::to_string_pretty(state)?;
    fs::write(&config.state_file, json)?;
    Ok(())
}

impl Config {
    fn victoriametrics_enabled(&self) -> bool {
        self.vm_url.is_some()
    }
}

async fn write_to_victoriametrics(
    client: &Client,
    vm_url: &str,
    workout: &WorkoutMetrics,
    workout_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let timestamp_ms = if workout.timestamp > 0.0 {
        (workout.timestamp * 1000.0) as i64
    } else {
        chrono::Utc::now().timestamp_millis()
    };

    let fields = [
        ("workouts_distance_meters", workout.distance),
        ("workouts_duration_seconds", workout.duration),
        ("workouts_calories", workout.calories),
        ("workouts_stroke_rate_avg", workout.spm),
        ("workouts_heart_rate_avg", workout.hr),
        ("workouts_rest_distance", workout.rest_distance),
        ("workouts_rest_time", workout.rest_time),
    ];

    let mut lines = Vec::new();
    for (metric_name, value) in fields {
        let line = serde_json::json!({
            "metric": {
                "__name__": metric_name,
                "workout_id": workout_id,
                "username": &workout.username,
                "machine_type": &workout.machine_type,
                "workout_type": &workout.workout_type,
                "date": &workout.date,
            },
            "values": [value],
            "timestamps": [timestamp_ms],
        });
        lines.push(serde_json::to_string(&line)?);
    }

    let body = format!("{}\n", lines.join("\n"));

    let resp = client
        .post(format!("{}/api/v1/import", vm_url))
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(body)
        .send()
        .await?;

    if resp.status().is_success() {
        info!("Wrote workout {} to VictoriaMetrics", workout_id);
        Ok(())
    } else {
        let status = resp.status();
        let err_text = resp.text().await.unwrap_or_default();
        Err(format!(
            "VictoriaMetrics returned {}: {}",
            status, err_text
        )
        .into())
    }
}

// ============================================================================
// Concept2 API
// ============================================================================

fn api_headers(config: &Config) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        format!("Bearer {}", config.api_token)
            .parse()
            .unwrap(),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        "application/json".parse().unwrap(),
    );
    headers
}

async fn fetch_user_id(config: &Config) -> Result<(String, String), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = format!("{}/users/me", config.concept2_api_base);
    let resp = client
        .get(&url)
        .headers(api_headers(config))
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    resp.error_for_status_ref()?;
    let raw = resp.text().await?;
    debug!("fetch_user_id raw response: {}", raw);
    let body: ApiResponse<UserData> = serde_json::from_str(&raw)?;
    let user_id = body.data.id.to_string();
    let username = body.data.username.unwrap_or_else(|| user_id.clone());
    Ok((user_id, username))
}

async fn fetch_results_since(
    config: &Config,
    user_id: &str,
    updated_after: Option<String>,
) -> Result<Vec<WorkoutResult>, Box<dyn std::error::Error>> {
    let client = Client::new();
    let mut results = Vec::new();
    let mut page = 1;
    const PAGE_SIZE: u32 = 250;

    loop {
        let mut params = vec![("per_page", PAGE_SIZE.to_string())];
        if let Some(ref date) = updated_after {
            params.push(("updated_after", date.clone()));
        }
        params.push(("page", page.to_string()));

        let url = format!(
            "{}/users/{}/results",
            config.concept2_api_base, user_id
        );
        let resp = client
            .get(&url)
            .headers(api_headers(config))
            .query(&params)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;

        resp.error_for_status_ref()?;
        let raw = resp.text().await?;
        debug!("fetch_results_since page={} raw response: {}", page, raw);
        let body: ApiResponse<Vec<WorkoutResult>> = serde_json::from_str(&raw)?;
        let page_data = body.data;

        if let Some(meta) = &body.meta {
            if let Some(pagination) = &meta.pagination {
                debug!(
                    "Page {}/{} — got {} result(s)",
                    pagination.current_page,
                    pagination.total_pages,
                    page_data.len()
                );
                results.extend(page_data);
                if pagination.current_page >= pagination.total_pages {
                    debug!(
                        "Last page reached ({} >= {}), stopping",
                        pagination.current_page, pagination.total_pages
                    );
                    break;
                }
                page += 1;
            }
        } else {
            results.extend(page_data);
            break;
        }
    }

    Ok(results)
}

// ============================================================================
// Duration & Timestamp Parsing
// ============================================================================

fn parse_duration(raw: &WorkoutResult) -> f64 {
    // API returns time in tenths of seconds
    if let Some(tenths) = raw.time {
        return tenths as f64 / 10.0;
    }
    0.0
}

fn parse_timestamp(date_str: &str) -> f64 {
    if date_str.is_empty() {
        return 0.0;
    }

    let formats = [
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d",
    ];

    for fmt in &formats {
        let to_parse = if date_str.len() < 19 {
            date_str
        } else {
            &date_str[..19]
        };

        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(to_parse, fmt) {
            return DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc).timestamp() as f64;
        }
    }
    0.0
}

// ============================================================================
// Workout Conversion
// ============================================================================

fn workout_to_metrics(workout: &WorkoutResult, username: &str) -> WorkoutMetrics {
    let machine_type = workout.machine_type.as_deref().unwrap_or("unknown").to_string();
    let workout_type = workout.workout_type.as_deref().unwrap_or("unknown").to_string();
    let date = workout
        .date
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(10)
        .collect::<String>();

    let distance = (workout.distance.unwrap_or(0.0) as i64).max(0);
    let duration = parse_duration(workout) as i64;
    let calories = (workout.calories.unwrap_or(0.0) as i64).max(0);
    let spm = (workout.stroke_rate.unwrap_or(0.0) as i64).max(0);
    let hr = workout
        .heart_rate
        .as_ref()
        .and_then(|hr| hr.average)
        .unwrap_or(0.0) as i64;
    let rest_distance = (workout.rest_distance.unwrap_or(0.0) as i64).max(0);
    let rest_time = workout.rest_time.unwrap_or(0).max(0);
    let ts = parse_timestamp(
        workout
            .date_utc
            .as_deref()
            .or(workout.date.as_deref())
            .unwrap_or(""),
    ) as i64;

    WorkoutMetrics {
        username: username.to_string(),
        machine_type,
        workout_type,
        date,
        distance: distance as f64,
        duration: duration as f64,
        calories: calories as f64,
        spm: spm as f64,
        hr: hr as f64,
        rest_distance: rest_distance as f64,
        rest_time: rest_time as f64 / 10.0,
        timestamp: ts as f64,
    }
}

// ============================================================================
// Polling Loop
// ============================================================================

/// Safety overlap used when computing the incremental sync watermark.
///
/// The Concept2 API filters `updated_after` on the workout's *update* timestamp,
/// while the previous implementation persisted a *workout date* (local time, no
/// timezone). That mismatch made the watermark ~1h ahead of the real boundary
/// and silently skipped workouts uploaded shortly after the last synced one.
///
/// The state now stores `now - OVERLAP` at the end of each successful sync, so
/// every run re-fetches a safe window of recently updated workouts. Writes are
/// idempotent (same measurement/tags/timestamp), so the overlap is harmless.
const SYNC_OVERLAP: TimeDelta = TimeDelta::hours(24);

async fn sync_once(
    config: &Config,
    user_id: &str,
    username: &str,
    state: SyncState,
    vm: Option<(&Client, &str)>,
) -> Result<SyncState, Box<dyn std::error::Error>> {
    let updated_after = state.last_synced_at.clone();
    info!(
        "Fetching workouts updated_after={}",
        updated_after.as_deref().unwrap_or("beginning")
    );

    let workouts = fetch_results_since(config, user_id, updated_after).await?;
    info!("Fetched {} workout(s)", workouts.len());

    let mut new_count = 0;

    for workout in workouts {
        let wid = workout.id.to_string();
        let workout_metrics = workout_to_metrics(&workout, username);

        let write_result = if let Some((client, url)) = vm {
            write_to_victoriametrics(client, url, &workout_metrics, &wid).await
        } else {
            Ok(())
        };

        if let Err(e) = write_result {
            return Err(format!(
                "Failed to write workout {} to VictoriaMetrics: {}",
                wid, e
            )
            .into());
        }

        new_count += 1;
    }

    info!("Recorded {} new workout(s)", new_count);

    // The Concept2 API filters `updated_after` on the update timestamp, not on
    // the workout date. Persist a wall-clock watermark (with a safety overlap)
    // so late/backdated uploads are never skipped.
    let watermark = Utc::now() - SYNC_OVERLAP;

    Ok(SyncState {
        last_synced_at: Some(watermark.format("%Y-%m-%d %H:%M:%S").to_string()),
    })
}

async fn run_sync(
    config: &Config,
    user_id: &str,
    username: &str,
    vm: Option<(Client, String)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let vm_ref = vm.as_ref().map(|(c, u)| (c, u.as_str()));
    let state = load_state(config);
    let new_state = sync_once(config, user_id, username, state, vm_ref).await?;

    if let Err(e) = save_state(config, &new_state) {
        error!("Failed to save state: {}", e);
    }

    Ok(())
}

async fn run_once(config: Config, user_id: String, username: String) {
    let vm_enabled = config.victoriametrics_enabled();
    let vm_ref = if vm_enabled {
        let client = Client::new();
        Some((client, config.vm_url.as_ref().unwrap().clone()))
    } else {
        None
    };

    if let Err(e) = run_sync(&config, &user_id, &username, vm_ref).await {
        eprintln!("Sync failed: {}", e);
        std::process::exit(1);
    }
}

// ============================================================================
// Main
// ============================================================================

#[tokio::main]
async fn main() {
    // Set panic handler for better error reporting
    panic::set_hook(Box::new(panic_handler));
    
    // Force stderr output for Docker logs
    debug!("Binary started at {}", Utc::now());
    debug!("Attempting to load .env file...");
    
    match dotenv::dotenv() {
        Ok(_) => debug!("Loaded .env file successfully"),
        Err(e) => debug!("No .env file found or error: {}", e),
    }

    debug!("Reading environment variables...");
    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("FATAL: Missing required config: {}", e);
            eprintln!("Required: CONCEPT2_API_TOKEN, CONCEPT2_VM_URL (optional)");
            std::process::exit(1);
        }
    };
    
    debug!("Config loaded successfully");
    env_logger::Builder::from_default_env()
        .filter_level(
            config
                .log_level
                .to_uppercase()
                .parse()
                .unwrap_or(log::LevelFilter::Info),
        )
        .format_module_path(false)
        .try_init()
        .ok();

    info!("Configuration:");
    info!("  concept2_api_base: {}", config.concept2_api_base);
    info!("  state_file: {}", config.state_file.display());
    info!("  log_level: {}", config.log_level);
    info!("  vm_url: {}", config.vm_url.as_deref().unwrap_or("not set"));

    debug!("Authenticating with Concept2 API...");
    let (user_id, username) = match fetch_user_id(&config).await {
        Ok((user_id, username)) => (user_id, username),
        Err(e) => {
            error!("FATAL: Failed to authenticate: {}", e);
            std::process::exit(1);
        }
    };
    info!("Authenticated as user_id={} username={}", user_id, username);

    debug!("Starting sync...");
    run_once(config, user_id, username).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    const VM_IMAGE: &str = "victoriametrics/victoria-metrics:v1.101.0";
    const CONTAINER_NAME: &str = "concept2-e2e-vm";

    #[tokio::test]
    async fn test_write_to_victoriametrics() {
        // Clean up any previous container, then start VictoriaMetrics
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", CONTAINER_NAME])
            .output();

        std::process::Command::new("docker")
            .args([
                "run", "-d",
                "--name", CONTAINER_NAME,
                "-p", "8428",
                VM_IMAGE,
                "-storageDataPath=/data",
                "-retentionPeriod=10y",
                "-httpListenAddr=:8428",
            ])
            .output()
            .expect("failed to start VictoriaMetrics container");

        let host_port = docker_mapped_port(CONTAINER_NAME, 8428);
        let vm_url = format!("http://localhost:{}", host_port);

        // Wait for VM to be ready
        let http_client = Client::new();
        let mut ready = false;
        for _ in 0..60 {
            if http_client
                .get(format!("{}/health", vm_url))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false)
            {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        assert!(ready, "VictoriaMetrics did not become ready");

        let workout = WorkoutMetrics {
            username: "testuser".to_string(),
            machine_type: "rower".to_string(),
            workout_type: "FixedTimeSplits".to_string(),
            date: "2025-01-01".to_string(),
            distance: 5000.0,
            duration: 1200.0,
            calories: 100.0,
            spm: 24.0,
            hr: 140.0,
            rest_distance: 0.0,
            rest_time: 0.0,
            timestamp: Utc::now().timestamp() as f64,
        };

        let result = write_to_victoriametrics(&http_client, &vm_url, &workout, "test123").await;
        assert!(
            result.is_ok(),
            "write to VM failed: {:?}",
            result.err()
        );

        // Give VM a moment to index
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;

        let now = Utc::now().timestamp();
        let resp = http_client
            .get(format!(
                "{}/api/v1/query_range?query=workouts_distance_meters&start={}&end={}&step=60",
                vm_url, now - 86400, now + 3600
            ))
            .send()
            .await
            .expect("failed to query VM");
        let text = resp.text().await.expect("failed to read response");
        assert!(
            text.contains("workouts_distance_meters"),
            "expected metric in VM response:\n{}",
            text
        );

        // Clean up
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", CONTAINER_NAME])
            .output();
    }

    /// Returns the host port mapped to the container's internal port.
    fn docker_mapped_port(container_name: &str, internal_port: u16) -> u16 {
        let output = std::process::Command::new("docker")
            .args(["port", container_name, &format!("{}/tcp", internal_port)])
            .output()
            .expect("failed to run `docker port`");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let line = stdout.lines().next().unwrap_or("");
        let port = line
            .rsplit(':')
            .next()
            .unwrap_or(line.trim())
            .trim()
            .parse::<u16>()
            .expect("failed to parse mapped port from `docker port` output");
        port
    }
}
