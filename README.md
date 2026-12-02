# GPS Tracker на Rust (Tokio + NMEA + Serial/GPSD + Sled)

Асинхронный сервис для сбора GPS-координат с последовательного порта или демона `gpsd`, реверсивного геокодинга (Nominatim) и построения маршрутов (OSRM) с локальным кешированием в `sled`.

## Требования

* Установленный тулчейн Rust (`cargo`, `rustc`)
* В Linux для сборки `tokio-serial` может потребоваться пакет `libudev-dev` (`sudo apt install libudev-dev pkg-config`)

## Запуск

1. **Режим Serial-порта** (по умолчанию `/dev/ttyUSB0`, скорость `9600` бод):
   ```bash
   cargo run --release
   ```

2. **Режим GPSD** (подключение к `127.0.0.1:2947`):
   ```bash
   cargo run --release -- gpsd
   ```
