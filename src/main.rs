use anyhow::{Context, Result};
use chrono::Utc;
use nmea::ParseResult;
use reqwest::Client;
use serde_json::Value;
use sled::Db;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::signal;
use tokio::time::interval;
use tokio_serial::SerialPortBuilderExt;

const DEST_LAT: f64 = 52.5200;
const DEST_LON: f64 = 13.4050;
const CACHE_TTL_SECONDS: i64 = 86400;

#[tokio::main]
async fn main() -> Result<()> {
    let db = sled::open("gps_cache").context("Не удалось открыть базу данных sled")?;

    let client = Client::builder()
        .user_agent("RustGpsTracker/1.0 (contact@example.com)")
        .timeout(Duration::from_secs(10))
        .build()?;

    let db_periodic = db.clone();
    let client_periodic = client.clone();
    tokio::spawn(async move {
        update_cache_periodically(db_periodic, client_periodic).await;
    });

    let db_watcher = db.clone();
    let client_watcher = client.clone();
    tokio::spawn(async move {
        watch_cache_triggers(db_watcher, client_watcher).await;
    });

    let mode = std::env::args().nth(1).unwrap_or_else(|| "serial".to_string());

    let db_reader = db.clone();
    let client_reader = client.clone();
    tokio::spawn(async move {
        loop {
            let res = match mode.as_str() {
                "gpsd" => read_nmea_from_gpsd("127.0.0.1:2947", &db_reader, &client_reader).await,
                _ => read_nmea_from_serial("/dev/ttyUSB0", 9600, &db_reader, &client_reader).await,
            };

            if let Err(e) = res {
                eprintln!("[Ошибка чтения GPS ({})]: {:#}. Переподключение через 5 сек...", mode, e);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    });

    println!("GPS-сервис запущен. Нажмите Ctrl+C для завершения.");
    signal::ctrl_c().await?;
    println!("Завершение работы и сброс кеша на диск...");
    db.flush_async().await?;
    Ok(())
}

async fn read_nmea_from_serial(port_name: &str, baud_rate: u32, db: &Db, client: &Client) -> Result<()> {
    let port = tokio_serial::new(port_name, baud_rate)
        .open_native_async()
        .with_context(|| format!("Не удалось открыть порт {}", port_name))?;

    println!("Подключено к Serial-порту: {}", port_name);
    let mut reader = BufReader::new(port).lines();

    while let Some(line) = reader.next_line().await? {
        process_nmea_line(&line, db, client).await;
    }
    Ok(())
}

async fn read_nmea_from_gpsd(addr: &str, db: &Db, client: &Client) -> Result<()> {
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("Не удалось подключиться к GPSD по адресу {}", addr))?;

    stream.write_all(br#"?WATCH={"enable":true,"nmea":true}"#).await?;
    stream.write_all(b"\n").await?;
    println!("Подключено к GPSD: {}", addr);

    let mut reader = BufReader::new(stream).lines();

    while let Some(line) = reader.next_line().await? {
        if line.starts_with('$') {
            process_nmea_line(&line, db, client).await;
        }
    }
    Ok(())
}

async fn process_nmea_line(line: &str, db: &Db, client: &Client) {
    if let Ok(ParseResult::GGA(data)) = nmea::parse_str(line) {
        if let (Some(lat), Some(lon)) = (data.latitude, data.longitude) {
            let alt = data.altitude.unwrap_or(0.0);
            println!("\n[GPS Fix] Широта: {:.5}°, Долгота: {:.5}°, Высота: {:.1}м", lat, lon, alt);

            let lat_r = (lat * 10_000.0).round() / 10_000.0;
            let lon_r = (lon * 10_000.0).round() / 10_000.0;

            let location = reverse_geocode(lat_r, lon_r, client, db, false)
                .await
                .unwrap_or_else(|e| format!("Ошибка геокодинга: {}", e));
            println!("Адрес: {}", location);

            let route = get_route(lat_r, lon_r, DEST_LAT, DEST_LON, client, db, false)
                .await
                .unwrap_or_else(|e| format!("Ошибка маршрута: {}", e));
            println!("Маршрут: {}", route);
        }
    }
}

async fn reverse_geocode(lat: f64, lon: f64, client: &Client, db: &Db, force_refresh: bool) -> Result<String> {
    let key = format!("geocode:{:.4}:{:.4}", lat, lon);
    let ts_key = format!("timestamp:{}", key);

    if !force_refresh {
        if let Some(cached) = db.get(&key)? {
            return Ok(String::from_utf8(cached.to_vec())?);
        }
    }

    let url = format!(
        "https://nominatim.openstreetmap.org/reverse?format=json&lat={}&lon={}",
        lat, lon
    );
    let res: Value = client.get(&url).send().await?.json().await?;
    let location = res["display_name"].as_str().unwrap_or("Неизвестное место").to_string();

    db.insert(&key, location.as_bytes())?;
    db.insert(&ts_key, Utc::now().timestamp().to_string().as_bytes())?;
    Ok(location)
}

async fn get_route(
    lat_from: f64,
    lon_from: f64,
    lat_to: f64,
    lon_to: f64,
    client: &Client,
    db: &Db,
    force_refresh: bool,
) -> Result<String> {
    let key = format!("route:{:.4}:{:.4}:{:.4}:{:.4}", lat_from, lon_from, lat_to, lon_to);
    let ts_key = format!("timestamp:{}", key);

    if !force_refresh {
        if let Some(cached) = db.get(&key)? {
            return Ok(String::from_utf8(cached.to_vec())?);
        }
    }

    let url = format!(
        "http://router.project-osrm.org/route/v1/driving/{},{};{},{}?overview=false",
        lon_from, lat_from, lon_to, lat_to
    );
    let res: Value = client.get(&url).send().await?.json().await?;

    if let Some(routes) = res["routes"].as_array() {
        if let Some(first_route) = routes.first() {
            let dist = first_route["distance"].as_f64().unwrap_or(0.0);
            let dur = first_route["duration"].as_f64().unwrap_or(0.0);
            let route_info = format!("Дистанция: {:.0} м, Время в пути: {:.0} сек", dist, dur);

            db.insert(&key, route_info.as_bytes())?;
            db.insert(&ts_key, Utc::now().timestamp().to_string().as_bytes())?;
            return Ok(route_info);
        }
    }
    Ok("Маршрут не найден".to_string())
}

async fn watch_cache_triggers(db: Db, client: Client) {
    let mut subscriber = db.watch_prefix("geocode:");

    while let Some(event) = (&mut subscriber).await {
        if let sled::Event::Insert { key, .. } = event {
            if let Ok(key_str) = std::str::from_utf8(&key) {
                let parts: Vec<&str> = key_str.split(':').collect();
                if parts.len() == 3 {
                    if let (Ok(lat), Ok(lon)) = (parts[1].parse::<f64>(), parts[2].parse::<f64>()) {
                        println!("[Триггер кеша] Обновлена геопозиция ({}, {}). Пересчет маршрута...", lat, lon);
                        let _ = get_route(lat, lon, DEST_LAT, DEST_LON, &client, &db, true).await;
                    }
                }
            }
        }
    }
}

async fn update_cache_periodically(db: Db, client: Client) {
    let mut ticker = interval(Duration::from_secs(3600));
    ticker.tick().await;

    loop {
        ticker.tick().await;
        println!("[Таймер кеша] Запуск плановой проверки и обновления...");
        let now = Utc::now().timestamp();

        for item in db.scan_prefix("timestamp:") {
            if let Ok((ts_key, ts_val)) = item {
                if let (Ok(ts_key_str), Ok(ts_str)) = (
                    std::str::from_utf8(&ts_key),
                    std::str::from_utf8(&ts_val),
                ) {
                    if let Ok(timestamp) = ts_str.parse::<i64>() {
                        if now - timestamp > CACHE_TTL_SECONDS {
                            let data_key = ts_key_str.trim_start_matches("timestamp:");
                            let _ = db.remove(data_key);
                            let _ = db.remove(&ts_key);
                            println!("[Очистка кеша] Удалена устаревшая запись: {}", data_key);
                        }
                    }
                }
            }
        }

        for item in db.scan_prefix("route:") {
            if let Ok((route_key, _)) = item {
                if let Ok(key_str) = std::str::from_utf8(&route_key) {
                    let parts: Vec<&str> = key_str.split(':').collect();
                    if parts.len() == 5 {
                        if let (Ok(lat_f), Ok(lon_f), Ok(lat_t), Ok(lon_t)) = (
                            parts[1].parse::<f64>(),
                            parts[2].parse::<f64>(),
                            parts[3].parse::<f64>(),
                            parts[4].parse::<f64>(),
                        ) {
                            println!("[Обновление кеша] Актуализация маршрута: {}", key_str);
                            let _ = get_route(lat_f, lon_f, lat_t, lon_t, &client, &db, true).await;
                        }
                    }
                }
            }
        }

        println!("[Таймер кеша] Обновление успешно завершено в {}", Utc::now().to_rfc3339());
    }
}
