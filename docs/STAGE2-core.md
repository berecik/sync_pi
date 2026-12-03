# Etap 2: rdzeń w Rust — wyniki (2026-11-30)

Przestrzeń robocza `core/`:

| Pakiet | Rola |
|---|---|
| `sync-proto` | format na łączu: nagłówek ramki, fragmentacja, okno duplikatów, składanie w stałym buforze, kodowanie zdarzeń. `no_std`, bez sterty, bez zależności. |
| `sync-node` | węzeł: stan obiektów (ostatni zapis wygrywa, nagrobki, uzgadnianie), lista węzłów, transporty, przekazywanie. |
| `sync-ffi` | interfejs C (`include/sync_core.h`), biblioteka statyczna `libsynccore.a`. |
| `zgate` | narzędzie z etapu 1. |

## Transporty

- `udp` — multicast na wszystkich (albo wybranych) interfejsach naraz; host na
  kilku sieciach przekazuje wiadomości między interfejsami (raz na wiadomość,
  limit przeskoków).
- `zenoh` — każdy węzeł jest routerem Zenoh łączącym się ze wszystkim, co
  wykryje; opcjonalnie stałe adresy (`connect`) dla VPN.
- `mem` — sieć w pamięci do testów (opóźnienia, duplikaty, odwrócona
  kolejność, izolacja węzła).

Węzeł wysyła każdą wiadomość wszystkimi transportami i przyjmuje pierwszą
kopię. Między transportami przekazuje tylko wtedy, gdy jednym z nich jest
szyna (`Class::Bus`, w etapie 5: N2K, 0183).

## Co sprawdzono

| Sprawdzenie | Wynik |
|---|---|
| `sync-proto`: 11 testów (nagłówek, fragmentacja w dowolnej kolejności, bufor stały, duplikaty, kodowanie) | przechodzą na macOS i Linuksie |
| `sync-proto` dla `thumbv6m-none-eabi` (Cortex-M0+) | kompiluje się |
| `sync-node`: 16 testów wielu węzłów w jednym procesie | przechodzą na macOS i Linuksie |
| Dwa celowo wprowadzone błędy (brak usuwania duplikatów; przyjmowanie starszej wersji) | oba wykryte przez testy |
| Test w C przez `sync_core.h`, prawdziwy multicast UDP | przechodzi na macOS i Linuksie |
| macOS ↔ Linux, oba transporty | węzły widzą się jako `[udp, zenoh]` |
| Laboratorium: dwa łącza A–B, jedno wyłączone, 10 Hz, sam Zenoh | przerwa 7,3 s, 72 wiadomości stracone |
| To samo, `udp` + `zenoh` | **0 straconych**, także do węzła C za węzłem B |
| Łańcuch A–B–C, sam `udp` | wszyscy słyszą wszystkich; A widzi C jako „relayed 1” |

Testy wielu węzłów obejmują: widok (bez echa, dla nowego węzła), tworzenie,
zmianę i usuwanie obiektów, scalanie obiektów sprzed pierwszej synchronizacji,
konflikt po rozdzieleniu sieci, spóźnioną starszą wersję, dołączenie węzła po
czasie, usunięcie pod nieobecność węzła, dwie drogi naraz i utratę jednej,
węzeł łączący sieć IP z szyną, wyłączone przekazywanie, duży obiekt w małych
ramkach z duplikatami i odwróconą kolejnością, odroczenie zmiany przez
aplikację, restart ze stanem z pliku, przekazanie nieznanych rodzajów zdarzeń.

## Uruchamianie

    cd core
    cargo test -p sync-proto -p sync-node
    cargo build -p sync-proto --target thumbv6m-none-eabi --release
    ./sync-ffi/tests/run.sh
    ./target/release/syncnode NAZWA --secs 20          # węzeł testowy
    cd zgate && LAB_BIN=$PWD/../target/release/syncnode unshare -Urnm ./netlab.sh 30 "--hz 10" "--hz 10" "--hz 10" "ip -n a link set ab0 down"

## Różnice wobec planu

- Budowanie z CMake przesunięte do etapu 3, razem z wpięciem we wtyczkę.
- Treść punktów i tras pozostaje nieprzezroczystym blokiem tworzonym przez
  wtyczkę (dziś JSON); rdzeń zna tylko identyfikator, czas zmiany i skrót.
- Progi „czy widok się zmienił” i cisza po zastosowaniu zdalnego widoku
  zostają we wtyczce: zależą od zachowania okna, nie od sieci.
- Nie przeniesiono z 0.2: automatycznych łączy unicast (zastępuje je Zenoh)
  i mDNS (wraca w etapie 6 jako ogłoszenie bramki klienta).

## Otwarte

- Wybór podzbioru interfejsów działa w `udp`; w `zenoh` tylko „wszystkie”
  albo „jeden”.
- Zenoh zostawia wątki po zamknięciu sesji (etap 1, T13).
- Na węźle widzianym przez Zenoh przez inny węzeł, bez drogi `udp`, przerwa
  po zaniku łącza pozostaje (7–12 s).
