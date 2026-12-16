# Engine Diag — Monitor magistrali CAN i telemetrii pojazdu wodorowego

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](https://opensource.org/licenses/MIT)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6?logo=windows)](https://github.com/radmar8985/engine-diag/releases/latest)
[![Tauri](https://img.shields.io/badge/Tauri-v2-FFC131?logo=tauri&logoColor=black)](https://tauri.app/)
[![Svelte](https://img.shields.io/badge/Svelte-5-FF3E00?logo=svelte&logoColor=white)](https://svelte.dev/)
[![Rust](https://img.shields.io/badge/Rust-2021-000000?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Release](https://img.shields.io/github/v/release/radmar8985/engine-diag)](https://github.com/radmar8985/engine-diag/releases/latest)

**Engine Diag** to desktopowa aplikacja diagnostyczno-telemetryczna przeznaczona do monitorowania w czasie rzeczywistym, wizualizacji danych oraz dwukierunkowego sterowania układami pojazdu napędzanego ogniwem paliwowym (wodorowym). Aplikacja łączy bezpośrednią komunikację z magistralą **CAN (PCAN-USB, dekodowanie DBC)** z podglądem telemetrii z bazy **PostgreSQL / TimescaleDB**.

> **About (English summary):** *Engine Diag is an open-source Windows desktop application built with Tauri v2, Rust, and Svelte 5 for real-time CAN bus diagnostics (PEAK PCAN-USB with DBC signal decoding), fuel-cell controller (FCCU/MCU) monitoring and control, and PostgreSQL/TimescaleDB telemetry visualization for hydrogen fuel-cell vehicles.*

---

## Spis treści

- [Do czego służy aplikacja?](#do-czego-służy-aplikacja)
- [Co zostało zaimplementowane](#co-zostało-zaimplementowane)
- [Pobieranie i instalacja](#pobieranie-i-instalacja)
- [Konfiguracja](#konfiguracja)
- [Stos technologiczny](#stos-technologiczny)
- [Architektura projektu](#architektura-projektu)
- [Uruchomienie i budowanie ze źródeł](#uruchomienie-i-budowanie-ze-źródeł)
- [Testy](#testy)
- [Code Signing Policy & Privacy Policy (SignPath Foundation)](#code-signing-policy--privacy-policy-signpath-foundation)
- [Licencja](#licencja)

---

## Do czego służy aplikacja?

Aplikacja powstała jako narzędzie inżynierskie i stanowiskowe do diagnostyki pojazdu elektrycznego z wodorowym ogniwem paliwowym (obsługuje komunikaty sterowników **FCCU**, **MCU**, **SWU**, **CCU**, **LCU** oraz ogniw typu **Protium**). Pozwala zespołowi konstrukcyjnemu oraz operatorom stanowiska testowego na:

- **Podgląd telemetrii na żywo** — napięć, prądów, mocy, temperatur, ciśnień wodoru (LP/HP), przepływu H₂, prędkości pojazdu i obrotów silnika.
- **Diagnostykę błędów i stanów sterowników** — bieżące wykrywanie aktywnych błędów MCU (`MCU_FAULTS`), awarii oświetlenia LCU, stanu magistrali CAN oraz wersji firmware sterownika FCCU.
- **Aktywne sterowanie przez magistralę CAN** — załączanie systemu FCCU, sterowanie zaworem głównym, ręcznym przedmuchem (*purge*), wentylatorem (tryb ręczny, liniowy lub regulator PID) oraz oświetleniem pojazdu.
- **Analizę danych bazodanowych** — podgląd pomiarów z zewnętrznej bazy **PostgreSQL / TimescaleDB** (zakładka *Grafana*) z możliwością zmiany parametrów połączenia bez ponownej kompilacji aplikacji.

---

## Co zostało zaimplementowane

### 1. Moduł CAN (`PCAN-USB` + automatyczne dekodowanie `DBC`)
- **Obsługa sprzętowa PCAN-USB (500 kbit/s)** — dynamiczne ładowanie systemowej biblioteki `PCANBasic.dll` przez FFI (`libloading`), automatyczne skanowanie kanałów `PCAN_USBBUS1`–`PCAN_USBBUS8` (lub wybór kanału przez `PCAN_CHANNEL`), ciągłe nasłuchiwanie USB w tle (*auto-reconnect*), natychmiastowe wykrywanie fizycznego odłączenia kabla oraz ręczne łączenie/rozłączanie z poziomu interfejsu.
- **Parser plików DBC (`can_decode`)** — automatyczne rozpakowywanie ramek CAN (29-bit Extended ID) ze skalowaniem, przesunięciami i kolejnością bajtów na podstawie wbudowanego pliku [`src-tauri/can/vehicle.dbc`](src-tauri/can/vehicle.dbc) (z możliwością nadpisania własnym plikiem przez zmienną `DBC_FILE_PATH`).
- **Wysoka częstotliwość akwizycji** — odczyt bufora PCAN z częstotliwością **100 Hz** (zachowanie wszystkich próbek przepływomierza wodoru `FCCU_HYDROGEN`) oraz odświeżanie telemetrii UI z częstotliwością **50 Hz**.
- **Wykresy na żywo (okno 60 s, Plotly.js)** z obliczaniem statystyk (*bieżąca*, *średnia*, *wartość skuteczna RMS*):
  - napięcie ogniwa paliwowego (`FC`),
  - prąd ogniwa paliwowego (`FC`),
  - przepływ wodoru (`H₂`, `Ln/min`) wraz z licznikiem całkowitego zużycia (`Ln`).
- **Rozbudowane panele telemetryczne**:
  - *Pasek stanu FCCU*: stan systemu, zawór główny, zawór przedmuchu, stan/wypełnienie/obroty wentylatora, wersja firmware i `Build ID`.
  - *Wodór i środowisko (FCCU)*: ciśnienie H₂ niskiego (LP) i wysokiego (HP) stopnia, napięcie czujnika wycieku H₂, zużycie całkowite H₂, temperatura ogniwa, temperatura, wilgotność i ciśnienie atmosferyczne.
  - *Zasilanie i prądy (FCCU & MCU)*: moc ogniwa (W), energia (Wh), przetwornica DC/DC (V/A), prąd obciążenia, 3 czujniki prądu HO-10P, superkondensator (SC), sterownik silnika (MC), akumulator pomocniczy (AB).
  - *Napęd, sterowniki i diagnostyka (MCU / SWU / CCU / LCU)*: prędkość i RPM, napięcia pedałów gazu/hamulca i wyjść SCADE, stan MCU, typ pojazdu, zezwolenie na jazdę, stan CCU/SWU CAN, numer i czasy okrążeń (SWU), diagnostyka oświetlenia LCU (przód/tył) oraz lista aktywnych błędów `MCU_FAULTS`.
- **Dwukierunkowe sterowanie CAN (TX)**:
  - *Komendy FCCU*: włączanie/wyłączanie systemu (`0x510`), zaworu głównego (`0x511`), przedmuchu (`0x512`), wentylatora z suwakiem wypełnienia PWM 0–100% (`0x513`). Przyciski blokują się w stanie oczekiwania aż do otrzymania ramki zwrotnej potwierdzającej zmianę stanu (z timeoutem 4 s).
  - *Ustawienia FCCU*: tryb wentylatora (Ręczny / Liniowy temp. / Regulator PID), parametry PID (`P`, `I`, `D` aktywne wyłącznie w trybie PID — `0x520`) oraz interwał między przedmuchami (`0x521`).
  - *Sterowanie oświetleniem (`MCU_LIGHTING`, `0x400`)*: światła główne, pozycyjne, STOP, lewy i prawy kierunkowskaz, światła awaryjne.

### 2. Moduł bazodanowy — zakładka *Grafana* (`PostgreSQL / TimescaleDB`)
- Asynchroniczny strumień odczytu danych z tabeli `sensor_readings` (co 500 ms) za pomocą `tokio-postgres`.
- Panel konfiguracji bazy w interfejsie (Host, Port, Baza danych, Użytkownik, Hasło) z walidacją, podglądem statusu połączenia, ręcznym rozłączaniem/ponownym łączeniem oraz zapisem ustawień do pliku `.env` i `localStorage`.
- 5 wykresów czasowych na żywo: napięcia (`U_FC`, `U_SC`, `U_MC`), prądy (`I_FC`, `I_SC`, `I_MC`), temperatura, prędkość obrotowa (RPM) oraz moce (`P_FC`, `P_SC`, `P_MC`).

### 3. Wspólny panel boczny i zarządzanie stanem połączeń
- Karty pomiarów na żywo z kolorowymi wskaźnikami przekroczenia progów (`normal` / `warning` / `alarm`).
- Przełączanie między źródłami danych (`Grafana` / `CAN`) oraz bezpieczne wygaszanie (*disabled*) nieaktywnych paneli przy braku połączenia z bazą lub adapterem PCAN-USB.

### 4. Automatyczne aktualizacje (OTA Updater)
- Wbudowane sprawdzanie dostępności nowych wersji przy uruchomieniu aplikacji (`@tauri-apps/plugin-updater`) bezpośrednio z GitHub Releases (`latest.json`).
- Baner aktualizacji z opisem wydania, paskiem postępu pobierania, kryptograficzną weryfikacją podpisu aktualizacji oraz automatycznym restartem aplikacji po instalacji (`@tauri-apps/plugin-process`).

---

## Pobieranie i instalacja

### Wymagania systemowe
- **System operacyjny:** Windows 10 / Windows 11 (64-bit, `x64`)
- **WebView2 Runtime:** wbudowany w Windows 11 oraz zaktualizowany Windows 10 (instalator NSIS automatycznie doinstalowuje w razie braku)
- **Dla zakładki CAN (opcjonalnie):** adapter **PEAK-System PCAN-USB** oraz zainstalowany sterownik **PCAN-Basic** (`PCANBasic.dll`) ze strony producenta [PEAK-System](https://www.peak-system.com/)
- **Dla zakładki Grafana (opcjonalnie):** dostęp do instancji bazy **PostgreSQL / TimescaleDB** z tabelą `sensor_readings`

### Instalacja gotowej wersji (zalecane)
1. Przejdź na stronę [**GitHub Releases**](https://github.com/radmar8985/engine-diag/releases/latest).
2. Pobierz najnowszy instalator dla systemu Windows: `engine-diag_<wersja>_x64-setup.exe`.
3. Uruchom pobrany plik instalatora i postępuj zgodnie z instrukcjami na ekranie.
4. Po instalacji kolejne wersje aplikacji mogą być pobierane i instalowane automatycznie za pomocą wbudowanego banera aktualizacji.

---

## Konfiguracja

### Zmienne środowiskowe (`.env`)
Aplikacja wczytuje opcjonalny plik `.env` przy starcie (parametry bazy można także zmieniać bezpośrednio w zakładce **Grafana**):

```env
# Konfiguracja PostgreSQL / TimescaleDB (zakładka Grafana)
PG_HOST=localhost
PG_PORT=5432
PG_USER=postgres
PG_PASSWORD=twoje_haslo
PG_DBNAME=engine_db

# Opcjonalnie: preferowany kanał adaptera PCAN-USB (np. 1..8 lub 0x51..0x58)
PCAN_CHANNEL=1

# Opcjonalnie: ścieżka do niestandardowego pliku DBC (domyślnie używany jest wbudowany vehicle.dbc)
DBC_FILE_PATH=src-tauri/can/vehicle.dbc
```

### Schemat tabeli dla zakładki *Grafana* (`PostgreSQL`)
Zakładka *Grafana* pobiera ostatni rekord z tabeli `sensor_readings` o następujących kolumnach:

```sql
CREATE TABLE sensor_readings (
    time TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    voltage1 DOUBLE PRECISION,
    voltage2 DOUBLE PRECISION,
    voltage3 DOUBLE PRECISION,
    current1 DOUBLE PRECISION,
    current2 DOUBLE PRECISION,
    current3 DOUBLE PRECISION,
    power1 DOUBLE PRECISION,
    power2 DOUBLE PRECISION,
    power3 DOUBLE PRECISION,
    temperature DOUBLE PRECISION,
    rpm DOUBLE PRECISION
);
```

---

## Stos technologiczny

| Warstwa | Technologia | Zastosowanie |
| :--- | :--- | :--- |
| **Framework desktopowy** | [Tauri v2](https://tauri.app/) | Natywny wrapper desktopowy, IPC, NSIS installer, OTA updater |
| **Backend** | [Rust (2021)](https://www.rust-lang.org/), [Tokio](https://tokio.rs/) | Wielowątkowa akwizycja CAN, asynchroniczny klient SQL, komendy IPC |
| **Magistrala CAN & DBC** | [`libloading`](https://crates.io/crates/libloading), [`can_decode`](https://crates.io/crates/can_decode) | Dynamiczne FFI do `PCANBasic.dll` oraz dekodowanie sygnałów DBC |
| **Baza danych** | [`tokio-postgres`](https://crates.io/crates/tokio-postgres), `dotenvy` | Asynchroniczne połączenie z PostgreSQL / TimescaleDB i obsługa `.env` |
| **Frontend** | [Svelte 5](https://svelte.dev/), [SvelteKit 2](https://kit.svelte.dev/), [TypeScript](https://www.typescriptlang.org/), [Vite 6](https://vite.dev/) | Reaktywny interfejs użytkownika i routing widoków |
| **Wizualizacja** | [Plotly.js](https://plotly.com/javascript/) (`plotly.js-dist-min`) | Interaktywne wykresy telemetryczne czasu rzeczywistego |
| **Testy** | [Vitest](https://vitest.dev/), Testing Library, [Playwright](https://playwright.dev/), `cargo test` | Testy jednostkowe, integracyjne oraz E2E |
| **CI/CD** | [GitHub Actions](https://github.com/radmar8985/engine-diag/actions) | Automatyczne budowanie instalatora NSIS i publikacja wydań z manifestem `latest.json` |

---

## Architektura projektu

```text
engine-diag/
├── .github/workflows/
│   └── release.yml                 # Pipeline CI/CD budowania i publikacji wydań (NSIS + updater)
├── src/                            # Frontend (Svelte 5 + SvelteKit + TypeScript)
│   ├── lib/
│   │   ├── components/
│   │   │   └── UpdateBanner.svelte # Baner i pasek postępu automatycznych aktualizacji
│   │   ├── services/api.ts         # Warstwa komunikacji z backendem Tauri (invoke/listen)
│   │   ├── utils/                  # Konfiguracje wykresów i formatery danych
│   │   ├── chartUtils.ts           # Okno czasowe 60 s, statystyki (avg, RMS)
│   │   ├── stores.ts               # Reaktywne magazyny stanu (pomiary, status CAN/DB)
│   │   ├── types.ts                # Definicje typów danych (EngineData, CanReadData itp.)
│   │   └── updater.ts              # Obsługa @tauri-apps/plugin-updater i restartu aplikacji
│   └── routes/
│       ├── +layout.svelte          # Panel boczny (sidebar), statusy połączeń, karty pomiarów
│       ├── grafana/+page.svelte    # Widok konfiguracji PostgreSQL i 5 wykresów telemetrycznych
│       └── can/+page.svelte        # Widok magistrali CAN, wykresów 60 s, diagnostyki i sterowania
├── src-tauri/                      # Backend natywny (Rust + Tauri v2)
│   ├── can/vehicle.dbc             # Definicje ramek i sygnałów CAN (FCCU, MCU, SWU, CCU, LCU, Protium)
│   ├── src/
│   │   ├── lib.rs                  # Logika strumieni CAN/PG, dekoder DBC, komendy Tauri
│   │   ├── pcan.rs                 # Wrapper FFI dla PCANBasic.dll (odczyt/zapis/auto-detekcja)
│   │   └── main.rs                 # Punkt wejścia aplikacji Windows
│   ├── tests/integration_tests.rs  # Testy integracyjne backendu Rust
│   ├── Cargo.toml                  # Zależności Rust
│   └── tauri.conf.json             # Konfiguracja Tauri, bundlera i updatera
└── tests/e2e/                      # Testy funkcjonalne End-to-End (Playwright)
```

---

## Uruchomienie i budowanie ze źródeł

### Wymagania developerskie
- [Node.js](https://nodejs.org/) (v20 lub v22+) oraz `npm`
- [Rust](https://rustup.rs/) (toolchain `stable`) oraz narzędzia kompilacji C++ dla Windows (Visual Studio Build Tools)

### Uruchomienie w trybie developerskim
```bash
git clone https://github.com/radmar8985/engine-diag.git
cd engine-diag
npm install
npm run tauri dev
```

### Budowanie wersji produkcyjnej (Release)
Zbudowanie samego pliku wykonywalnego (`src-tauri/target/release/engine-diag.exe`) bez generowania instalatorów:
```bash
npm run tauri build -- --no-bundle
```

Zbudowanie pełnego instalatora NSIS (wymaga ustawienia klucza podpisującego Tauri `TAURI_SIGNING_PRIVATE_KEY`, jeśli włączone jest `createUpdaterArtifacts`):
```bash
npm run tauri build -- --bundles nsis
```

---

## Testy

```bash
# Sprawdzenie typów Svelte i TypeScript
npm run check

# Testy jednostkowe i integracyjne (frontend Vitest + backend Rust)
npm run test

# Wyłącznie testy frontendu (Vitest)
npm run test:unit

# Wyłącznie testy backendu (Cargo)
npm run test:rust

# Testy funkcjonalne E2E (Playwright)
npm run test:e2e
```

---

## Code Signing Policy & Privacy Policy (SignPath Foundation)

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

### Signing Policy

- **Scope of signed artifacts:** Only official Windows application binaries (`engine-diag.exe`) and installers (`engine-diag_*_x64-setup.exe`) built transparently from this public repository via the official [GitHub Actions release workflow](.github/workflows/release.yml) are signed with the SignPath Foundation certificate.
- **Third-party components:** External hardware drivers (such as PEAK-System's `PCANBasic.dll`) are **not** bundled in this repository or installer and are **not** signed by this project; they are loaded dynamically from the user's system only when installed by the user.
- **Key management & security:** Private signing keys are stored and managed exclusively on SignPath's Hardware Security Modules (HSMs). Project maintainers do not have direct access to private signing keys. All team members with commit, review, or signing approval privileges enforce Multi-Factor Authentication (MFA) on both GitHub and SignPath.

### Team Roles

| Role | Members | Responsibilities |
| :--- | :--- | :--- |
| **Authors / Committers** | [@radmar8985](https://github.com/radmar8985) | Maintain source code, dependencies, and repository contents |
| **Reviewers** | [@radmar8985](https://github.com/radmar8985) | Review pull requests, code changes, dependencies, and CI/CD workflow changes |
| **Approvers** | [@radmar8985](https://github.com/radmar8985) | Review release builds and authorize production code signing requests in SignPath |

### Privacy Policy

> This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

Specifically, **Engine Diag** does **not** collect, store, or transmit any analytics, telemetry, crash reports, or personal data to the authors or third parties. The application performs only the following network communications:

1. **Application Update Check (GitHub Releases):** On startup, the desktop application performs a read-only HTTPS request to `https://github.com/radmar8985/engine-diag/releases/latest/download/latest.json` (using `@tauri-apps/plugin-updater`) to check whether a newer release is available. Downloading and installing an update occurs only when explicitly confirmed by the user.
2. **User-Configured Database Connection (PostgreSQL / TimescaleDB):** When configured and enabled by the user in the *Grafana* tab, the application connects directly to the PostgreSQL server specified by the user solely to query sensor telemetry (`sensor_readings`). Connection credentials are saved locally on the user's machine (`.env` / WebView `localStorage`) and are never transmitted anywhere else.
3. **Local Hardware Communication:** The *CAN* tab communicates strictly locally with an attached PCAN-USB adapter via `PCANBasic.dll` and performs no network requests.

---

## Licencja

Projekt jest udostępniany na licencji **MIT** — jest to otwarta licencja zatwierdzona przez OSI (*OSI-approved Open Source License*), bez podwójnego licencjonowania komercyjnego.
