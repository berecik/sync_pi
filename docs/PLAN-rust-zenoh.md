# sync_pi: plan przejścia na rdzeń w Rust + Zenoh

Stan na 2026-11-29. Wtyczka 0.2 (C++) działa na obu hostach testowych (macOS arm64, Linux x86-64) i zostaje w
użyciu, dopóki rdzeń w Rust jej nie zastąpi.

## Co zostało sprawdzone (spike, 2026-11-29)

- Biblioteka statyczna Rust z sesją Zenoh 1.10.2 za interfejsem C, wlinkowana
  do biblioteki współdzielonej C++ ładowanej przez `dlopen` (czyli tak jak
  wtyczka): działa na macOS arm64 i Linux x86-64.
- Budowanie od zera: ok. 1 min na każdym z hostów (cargo 1.96 / 1.98).
- Dwa procesy na jednym hoście oraz procesy na obu hostach znalazły się
  same, bez konfiguracji, i wymieniały publikacje w obie strony.
- Koszt: biblioteka ok. 13 MB na macOS (wtyczka 0.2: 0,35 MB), 398 pakietów
  w `Cargo.lock`.

- Ta sama biblioteka kompiluje się na iOS (`aarch64-apple-ios`) i Androida
  (`aarch64-linux-android`, NDK 29); tylko kompilacja, bez uruchomienia na
  urządzeniu.
- Wg dokumentacji Zenoh: do WebAssembly Zenoh w Rust się nie kompiluje;
  przeglądarka łączy się przez WebSocket z wtyczką `zenoh-plugin-remote-api`
  w `zenohd` (nie potwierdzone, czy da się ją osadzić we własnym programie).
  Oficjalnego wiązania dla Darta nie ma; są dwa społecznościowe
  (`zenoh_dart`: Android+Linux, `rk_zenoh`: także iOS/macOS/Windows).
- zenoh-pico (C, mikrokontrolery): Zephyr, Arduino, ESP-IDF, FreeRTOS,
  Raspberry Pi Pico, STM32 ThreadX; łącza TCP/UDP/serial, bez CAN.

Nie sprawdzone: przekazywanie między sieciami (tryb router), wybór
interfejsów, zachowanie przy zaniku łącza, zamykanie wątków Zenoh przy
wyładowaniu wtyczki.

## Czy Zenoh ma sens

Tak dla sieci IP i zarządzania zdarzeniami, pod warunkiem przejścia bramki z
etapu 1. Nie zastąpi własnego kodu tam, gdzie nie ma IP.

Za:
- wykrywanie węzłów, sesje, fragmentacja, niezawodność, klucze z wzorcami,
  zapytania (odpowiednik dzisiejszego digest/inventory/get) są gotowe;
- oficjalne wiązania C/C++ i klient TypeScript (web);
- ten sam stos co w DAS-SAR.

Przeciw / ograniczenia:
- brak łącza CAN i NMEA 0183: ścieżki NMEA zostają własnymi tunelami, a
  routing Zenoh ich nie obejmuje;
- mesh między sieciami wymaga węzłów w trybie `router` (wg dokumentacji węzły
  `peer` muszą być połączone każdy z każdym);
- protokół niezgodny z 0.1/0.2: wszystkie węzły aktualizuje się razem;
- duża zależność; brak oficjalnego wiązania dla Darta;
- logika aplikacji (ostatni zapis wygrywa, duplikaty NMEA, tożsamość szyny)
  i tak pozostaje naszym kodem.

Wniosek: rdzeń dostaje własną abstrakcję transportu. Zenoh jest jej pierwszą
implementacją, tunele NMEA kolejnymi. Jeśli Zenoh nie przejdzie etapu 1,
trzecią implementacją staje się port obecnego `sync_net` do Rust, bez zmiany
reszty planu.

## Architektura docelowa

```
OpenCPN ── wtyczka C++ (cienka: API wtyczek, okno ustawień)
              │  C ABI, odpytywanie z wątku GUI
        ┌─────┴──────────────────────────────────────────┐
        │ sync-core (Rust)                               │
        │  events   model zdarzeń, pochodzenie, duplikaty│
        │  gateway  bramka klienta (WebSocket/HTTP)      │
        │  state    punkty/trasy/widok, ostatni zapis    │
        │  nmea     wirtualna szyna, tożsamość szyny     │
        │  transport: zenoh │ udp-multicast │ N2K │ 0183 │
        │  ffi      interfejs C                          │
        └────────────────────────────────────────────────┘
        ten sam rdzeń jako demon bez OpenCPN (Raspberry Pi: SocketCAN, port szeregowy)
```

Zasady:
- wtyczka nie zna sieci; rdzeń nie zna wxWidgets ani API OpenCPN;
- wywołania zwrotne Zenoh przychodzą z jego wątków, więc rdzeń kolejkuje, a
  wtyczka odbiera zdarzenia w swoim zegarze (jak dziś);
- dane ze zdalnych szyn domyślnie trafiają do OpenCPN, nie na fizyczną szynę;
  nadawanie na kabel włącza się osobno dla szyny i rodzaju danych.

## Cele wdrożenia

| Cel | Postać | Uwagi |
|---|---|---|
| Wtyczka OpenCPN | rdzeń jako biblioteka statyczna + powłoka C++ | sprawdzone (spike) |
| Demon Linux / OpenPlotter | ten sam rdzeń z własnym `main`, pakiet .deb, usługa systemd | |
| Mikrokontroler (wymaganie) | warstwa protokołu (`no_std`) + tunel NMEA; na układach z Wi-Fi opcjonalnie zenoh-pico | końcówka, nie pełny węzeł; patrz niżej |
| Flutter iOS/Android/desktop | bramka klienta (WebSocket); później opcjonalnie rdzeń przez FFI | rdzeń kompiluje się na oba systemy |
| Flutter web / przeglądarka | bramka klienta (WebSocket) | jedyna możliwa droga |

Wniosek dla architektury: rdzeń dzieli się na dwie warstwy.
- `sync-proto` (`no_std`): model zdarzeń, ramkowanie, duplikaty, kodowanie
  tuneli NMEA. Idzie na każdy cel, także mikrokontroler.
- `sync-node` (std): Zenoh, stan, wirtualna szyna, bramka klienta, interfejs C.

## Mikrokontrolery

Wymaganie: kod protokołu ma działać na prostych, tanich układach (klasa
Cortex-M0+/RP2040, małe STM32, ESP32), także w dużej liczbie urządzeń.

Rola: **końcówka** — czujnik, wyświetlacz, przycisk, przekaźnik. Publikuje
i subskrybuje kilka rodzajów zdarzeń przez najbliższy węzeł; nie przechowuje
stanu sieci, nie przekazuje dalej, nie uzgadnia punktów i tras.

Co z tego wynika dla `sync-proto` (obowiązuje od etapu 2):
- `no_std`, bez wymaganej sterty: stałe bufory, brak alokacji w ścieżce
  odbioru i nadawania;
- zwarte kodowanie binarne zamiast JSON; jedno zdarzenie końcówki mieści się
  w jednym pakiecie N2K (223 bajty), a najprostsze w jednym zdaniu 0183;
- mały, stabilny podzbiór protokołu dla końcówek, wersjonowany osobno, żeby
  stare urządzenia działały z nowymi węzłami;
- żadnych założeń o zegarze czasu rzeczywistego ani o pamięci trwałej;
- kompilacja `sync-proto` na `thumbv6m-none-eabi` jest częścią testów od
  pierwszego dnia — to pilnuje, żeby zależność od systemu nie wróciła.

Łącza końcówek: CAN/N2K i UART/0183 (własny tunel, bez IP), a na układach
z Wi-Fi zenoh-pico w trybie klienta do węzła-routera albo ta sama bramka,
z której korzystają aplikacje. Przy dużej liczbie urządzeń węzły pełnią rolę
koncentratorów: końcówki nie obciążają siecią mesh, bo widzą tylko swój węzeł.

Docelowe limity pamięci (flash/RAM) ustalimy na pierwszym wybranym układzie;
dziś nie ma danych, żeby je uczciwie podać.

## Klient Flutter i web

Jedno API dla wszystkich klientów: **bramka klienta** wbudowana w każdy węzeł
(WebSocket + HTTP, własny prosty protokół, nie Zenoh). Powody: przeglądarka
nie ma innej drogi, iOS nie wymaga wtedy uprawnienia do multicastu, a
aplikacja jest mała. Klient natywny znajduje węzły przez DNS-SD, webowy
dostaje adres węzła, z którego został załadowany.

Bramka udostępnia:
- strumień zdarzeń (pozycja, AIS, instrumenty, punkty, trasy, widok) z filtrem;
- polecenia (zmiana widoku, edycja punktów i tras) — te same zdarzenia, które
  wysyła węzeł, więc „sterowanie" nie jest osobnym mechanizmem;
- listę węzłów i ich stan;
- mapy: kafelki z plików MBTiles węzła;
- adres strumienia ekranu wybranego węzła (xpra/VNC/WebRTC) — sam obraz idzie
  osobnym kanałem, nie przez rdzeń;
- uwierzytelnienie (token), bo to pierwsze miejsce, gdzie do sieci wchodzi
  urządzenie spoza zaufanych węzłów.

„Pełny klient" = własna mapa z kafelków + nakładki + sterowanie. Otwarte
zagadnienie: mapy S-57/CM93 nie są kaflami, a API wtyczek nie pozwala
narysować dowolnego obszaru do bitmapy. Do czasu rozwiązania (kandydat do
gałęzi core albo osobny generator kafli) pełny obraz map daje tylko
powielanie ekranu.

Późniejsza opcja: rdzeń wbudowany w aplikację natywną (FFI), żeby telefon
był pełnym węzłem sieci, także bez żadnego OpenCPN w pobliżu.

## OpenPlotter

Fakty z dokumentacji OpenPlotter i MacArthur HAT:
- centrum systemu to serwer Signal K; NMEA 0183, NMEA 2000 i Seatalk1
  wchodzą przez niego; OpenCPN ma jedno połączenie „Signal K, localhost:3000";
- Signal K: WebSocket `ws://…:3000/signalk/v1/stream`, strumień TCP 8375,
  NMEA 0183 po TCP 10110;
- aplikacje OpenPlotter to pakiety Debiana (v4: Debian 12 / Raspberry Pi OS
  64-bit); sposobu rejestracji aplikacji firm trzecich dokumentacja nie
  opisuje; udokumentowana droga rozszerzeń to wtyczki Signal K;
- OpenCPN instalowany jest z pakietu Debiana/PPA albo jako Flatpak;
- MacArthur HAT: 2 wejścia NMEA 0183 (optoizolowane) i 2 wyjścia, 1 port
  NMEA 2000 (nieizolowany, przez SPI), Seatalk1 tylko wejście, MAIANA na UART0.

Konsekwencje:
- w OpenPlotter dane docierają do OpenCPN jako Signal K, nie jako surowe NMEA.
  Model zdarzeń musi więc mieć trzy rodziny źródeł: zdanie 0183, ramka N2K,
  delta Signal K (bez tłumaczenia między nimi — to robi Signal K);
- główny punkt integracji to Signal K: demon subskrybuje strumień (ze
  znacznikiem źródła) i publikuje dane ze zdalnych węzłów z własną etykietą
  źródła, żeby priorytety źródeł w Signal K stawiały lokalne przed zdalnym;
- portów szeregowych nie współdzielimy z Signal K; bezpośrednio otwieramy
  tylko SocketCAN dla tunelu N2K (równoległy dostęp do `can0` — do
  sprawdzenia na sprzęcie);
- dystrybucja: pakiet .deb arm64 z usługą systemd oraz wtyczka OpenCPN dla
  wersji z pakietu Debiana (Flatpak wymaga osobnej budowy).

## Etapy

Każdy etap kończy się działającą, sprawdzoną całością.

### 1. Bramka: zachowanie Zenoh — ZROBIONE (2026-11-30)

Wyniki: `docs/STAGE1-zenoh-gate.md`. Zenoh zostaje transportem IP w
konfiguracji „każdy węzeł routerem". Nie daje wielu dróg naraz (przerwa
7–20 s po zaniku łącza), więc drugim transportem od początku jest port
`sync_net` (multicast UDP), a rdzeń usuwa duplikaty między transportami.

Zakres, który był do sprawdzenia:
- węzeł-router przekazujący między odseparowanymi segmentami (układ A–B–C jak
  w testach 0.2);
- ograniczenie do wybranych interfejsów;
- węzeł osiągalny tylko przez Tailscale (gossip, jeden znany adres);
- czas przełączenia po zaniku jednego z dwóch łączy;
- dwie instancje na jednym hoście; zużycie CPU i pamięci w spoczynku;
- czyste zamknięcie przy wyładowaniu biblioteki.

Wynik: tabela „działa / nie działa / obejście" i decyzja o transporcie IP.

### 2. Rdzeń i interfejs C — ZROBIONE (2026-11-30)

Wyniki: `docs/STAGE2-core.md`. Budowanie z CMake przesunięte do etapu 3.

Zakres:
- przestrzeń robocza cargo w `sync_pi/core` z podziałem `sync-proto`
  (`no_std`, bez sterty) / `sync-node`, budowana z CMake;
- zwarte kodowanie binarne zdarzeń i podzbiór protokołu dla końcówek;
- dwa transporty IP naraz (Zenoh `router-mesh` + port `sync_net`) i usuwanie
  duplikatów między nimi;
- `sync-proto` kompiluje się na `thumbv6m-none-eabi` (warunek zaliczenia);
- model zdarzeń i stan (port logiki z `sync_pi.cpp`: widok, przełączniki,
  punkty, trasy, nagrobki, uzgadnianie po przerwie);
- testy w czystym Rust: kilka węzłów w jednym procesie, bez OpenCPN.

### 3. Wtyczka 0.3 na rdzeniu — ZROBIONE (2026-11-30)

Wdrożona na obu hostach testowych; węzły widzą się jako `[udp, zenoh]`. Względem
0.2 chwilowo brakuje tunelu NMEA 2000 (wraca w etapie 5) i ogłaszania przez
mDNS (wraca w etapie 6). Kod 0.2 leży w `legacy-0.2/`.

Zakres:
- C++ zostaje tylko jako adapter API OpenCPN i okno ustawień;
- zgodność funkcji z 0.2 (lista węzłów, wybór sieci, przekazywanie);
- testy na sklonowanym bundlu z osobną przestrzenią kluczy, potem oba hosty
  naraz (0.2 i 0.3 nie rozmawiają ze sobą).

### 4. Wirtualna szyna NMEA — ZROBIONE (2026-11-30)

Wtyczka 0.4 na obu hostach testowych. Co jest:
- przechwytywanie: każde zdanie 0183 i AIS, które dostaje OpenCPN
  (`SetNMEASentence`/`SetAISSentence`), oraz PGN-y N2K z listy `N2kPgns`
  (API wtyczek nie ma subskrypcji „wszystko”);
- zdarzenie = treść + węzeł + numer szyny (`Node::bus_id`); czasu na łączu
  nie ma, bo zegary węzłów nie są zsynchronizowane;
- duplikaty po treści (`sync-node/src/bus.rs`, klucze w `sync-proto`):
  okno 0,5 s, AIS 3 s i po treści komunikatu radiowego (bez nadawcy zdania
  i numeru sekwencji); N2K po PGN + adres źródła + dane;
- echo: to, co węzeł podał aplikacji, wraca z niej jako „odebrane”; przez
  3 s nie jest uznawane za nowe (test na spóźnione echo);
- tożsamość szyny: węzeł, którego zgłoszenia pokrywają się z własnymi
  odbiorami, jest oznaczany „same instruments” (lista węzłów, log). Blokada
  nadawania na wspólny kabel przyjdzie z nadawaniem, w etapie 5;
- wstrzykiwanie przez sterownik loopback OpenCPN (0183 i N2K) jako interfejs
  `sync-<nazwa węzła>`; bez sterownika: `PushNMEABuffer` (tylko 0183).

Sprawdzone: testy rdzenia (25 + 14), test C, trzy instancje OpenCPN (A z
wejściem UDP 0183 i szyną N2K, C na tej samej szynie N2K, B bez wejść):
pozycja z RMC i z PGN 129025 dotarła do B i C, każde zdarzenie raz, A i C
rozpoznały wspólną szynę; oba hosty: zdanie i PGN z trzeciego węzła
wstrzyknięte na obu.

Znane zachowania:
- wtyczka nie zna interfejsu, z którego OpenCPN odebrał dane (brak w API),
  więc cały OpenCPN jest jedną szyną;
- zdania generowane przez inne wtyczki też są udostępniane; `WMHVD` (wmm_pi)
  jest domyślnie wyłączone (`NmeaExclude`);
- zdania nadawane przez OpenCPN (ECRMB, ECAPB...) też idą na szynę, a
  OpenCPN na innym węźle przekaże je na swoje skonfigurowane wyjścia 0183;
- to, co OpenCPN sam nadaje na N2K, wraca do niego przez inny węzeł na tej
  samej szynie jako wejście `sync-<węzeł>` (adres źródła własnego nadawania
  nie jest znany wtyczce);
- brak limitu pasma: każde zdarzenie to jeden datagram na interfejs
  (limity: etap 5).

### 5. Tunele NMEA i autokonfiguracja — ZROBIONE (2026-12-03)

Wtyczka 0.5 na obu hostach testowych. Co jest:
- tunel = łącze między węzłami przez szynę instrumentów, dla węzłów bez
  sieci między sobą. Ramki (te same co w sieci) jadą w zastrzeżonym PGN
  130816 (fast packet, do 221 bajtów ramki) albo w zdaniu `$PSYNC,<base64>*hh`
  (do 52 bajtów ramki, zdanie ≤ 80 znaków). Kodowanie w `sync-proto`
  (`no_std`), logika w `sync-node/src/transport/tunnel.rs`;
- aplikacja tylko przenosi jednostki (`sc_tunnel_receive` / `sc_tunnel_next`);
  o tym, co i kiedy nadać, decyduje rdzeń. Ten sam interfejs posłuży
  demonowi (SocketCAN, port szeregowy) i końcówkom;
- autokonfiguracja we wtyczce: tunel używa każdego połączenia NMEA 2000
  i każdego połączenia NMEA 0183 z kierunkiem wyjściowym, jakie są
  skonfigurowane w OpenCPN (sprawdzane co 10 s); nic się nie wybiera;
- cisza na szynie: tunel nadaje tylko wtedy, gdy słyszy inny węzeł (90 s od
  ostatniej ramki). Tryb „wołaj” wysyła w ciszę jeden beacon na 30 s; bez
  niego węzeł tylko odpowiada. Domyślnie oba tunele odpowiadają, żaden nie
  woła — na szynie musi wołać co najmniej jeden węzeł;
- pasmo: limit bajtów na sekundę na węzeł (N2K 400, 0183 160), zapas na dwie
  jednostki; kolejka 48 kB, przy przepełnieniu wypadają najstarsze, a wymiana
  skrótów naprawia stratę;
- co idzie wolnym łączem: stan (widok, przełączniki, obiekty, komunikaty
  końcówek). Dane instrumentów z innych węzłów tylko po włączeniu
  (`TunnelNmea`). Z komunikatów „stanu bieżącego” czeka tylko najnowszy od
  danego nadawcy; małe i bieżące idą przed dużymi, także między jednostkami
  dużego obiektu, ale na zmianę, żeby obiekt nie czekał w nieskończoność;
- bez powtórzeń na szynie: węzeł nie przekazuje na szynę tego, co nadał
  węzeł obecny na tej szynie; wycofuje z kolejki komunikat, który ktoś inny
  zdążył już nadać; ten sam obiekt oferowany przez kilku posiadaczy idzie raz;
- limit zdarzeń NMEA udostępnianych w sieci: 300 na sekundę na węzeł
  (`NmeaRate`), nadmiar jest liczony i odrzucany;
- pętla w okablowaniu (ten sam komunikat wraca wiele razy) jest zgłaszana
  w stanie tunelu i w logu;
- węzeł nie bierze własnych przekazanych komunikatów, które wróciły
  multicastem lub przez Zenoh, za ścieżkę do nadawcy.

Sprawdzone: testy rdzenia (17 + 25 + 14 + 3), test C; dwie instancje OpenCPN
bez sieci między sobą, połączone tylko podstawioną szyną N2K, potem tylko
NMEA 0183 po UDP: widok i punkt z trzeciego węzła (w sieci pierwszej
instancji) dotarły do drugiej przez tunel, lista węzłów pokazuje `n2k` /
`0183 (relayed 1)`; oba hosty widzą się jak dotąd, tunele nasłuchują.

Znane zachowania:
- OpenCPN przekazuje każde odebrane zdanie 0183 na wszystkie swoje wyjścia
  (multiplekser). Dwa OpenCPN-y połączone wyjście–wejście w obie strony bez
  filtra wyjściowego tworzą pętlę dla wszystkich zdań, także `$PSYNC`.
  Filtr wyjściowy połączenia nie blokuje tunelu (wtyczka pisze do sterownika
  bezpośrednio), więc można nim zamknąć pętlę;
- wtyczka nie wie, z którego połączenia przyszło zdanie ani PGN, więc
  wszystkie połączenia danego rodzaju są jednym tunelem;
- wmm_pi każdej instancji nadaje na N2K odchylenie magnetyczne (PGN 127258)
  co sekundę; inne węzły na tej szynie biorą je za dane instrumentu;
- po ponownym spotkaniu każdy posiadacz obiektu wysyła go osobno; na szynie
  łączy się to w jedno tylko wtedy, gdy kopie spotkają się w kolejce.

Poza zakresem, do osobnej decyzji: nadawanie danych instrumentów z innych
węzłów na fizyczną szynę N2K jako komunikatów nawigacyjnych (nie w tunelu).
Wymaga wyboru jednego nadającego węzła na wspólnej szynie i rozpoznawania
własnych retransmisji po treści bez adresu źródła; bez sprzętu do prób
(autopilot) zostaje wyłączone. Dla 0183 robi to już sam OpenCPN (multiplekser
i filtry wyjściowe).

### 6. Bramka klienta — ZROBIONE (2026-12-03)

Wtyczka 0.6. Opis protokołu: `docs/GATEWAY.md`. Co jest:
- jeden port TCP w rdzeniu (`sync-node/src/gateway/`), obsługiwany z `poll`,
  bez własnego wątku: WebSocket `/ws` ze zdarzeniami węzła jako JSON, zasoby
  HTTP (`/api/nodes`, `/api/state`, `/tiles`), wbudowana strona `/`;
- strumień: widok, przełączniki, obiekty (stan przy połączeniu, potem
  zmiany), NMEA 0183 i 2000 (własne i z innych węzłów, każde zdarzenie raz),
  lista węzłów co 5 s, lista zestawów map; klient może wybrać rodzaje;
- polecenia (tylko z tokenem sterowania): widok, przełączniki, utworzenie,
  zmiana i usunięcie obiektu. Węzeł wykonuje je tak, jak zmianę z innego
  węzła, i rozsyła dalej;
- tokeny: sterowanie wymaga tokenu (bez ustawionego tokenu nikt nie steruje);
  odczyt jest otwarty, chyba że ustawiono token odczytu;
- mapy: kafelki z plików MBTiles znalezionych w katalogach map OpenCPN,
  lista odświeżana co 30 s;
- ogłaszanie przez DNS-SD jako `_opencpn-sync._tcp`;
- strona testowa: mapa z kafli i siatki, własna pozycja (RMC/GLL/GGA, PGN
  129025/129026), cele AIS (VDM 1–3, 18, 19, nazwy z 5 i 24; PGN 129038/9),
  punkty i trasy, lista węzłów, sterowanie wspólnym widokiem;
- bramka jest domyślnie wyłączona; włącza się ją w zakładce „Clients”,
  token sterowania jest generowany przy pierwszym włączeniu.

Sprawdzone: testy rdzenia (9 testów bramki na prawdziwych gniazdach, razem
68), test C; OpenCPN z wejściem 0183 i bramką + drugi OpenCPN: klient
WebSocket dostał strumień NMEA, przestawił widok obu instancji i utworzył
punkt, który trafił do baz obu; bez tokenu to samo polecenie zostało
zignorowane; kafelki z katalogu map OpenCPN; ogłoszenie widoczne w `dns-sd`;
strona obejrzana w Chrome bez okna (mapa, punkt, węzły) i jej dekodowanie
NMEA/AIS uruchomione w Node.

Znane zachowania i braki:
- brak TLS: token idzie otwartym tekstem, więc tylko w zaufanej sieci albo
  przez VPN;
- strona nie była klikana ręcznie w przeglądarce ani na telefonie;
- mapy S-57/CM93 nie są kaflami, strona pokazuje dla nich tylko siatkę;
- klient dostaje surowe NMEA i sam je dekoduje; wspólny, zdekodowany stan
  nawigacyjny (pozycja, cele AIS) w rdzeniu byłby lepszy dla wielu klientów
  — do rozważenia w etapie 8;
- przeliczenie skali OpenCPN na poziom powiększenia mapy kaflowej zakłada
  metry na równiku; zgodność z tym, co widać w OpenCPN, nie była mierzona.

### 7. Demon i OpenPlotter
- rdzeń jako program: SocketCAN, port szeregowy, klient Signal K;
- pakiet .deb arm64 + usługa systemd; wtyczka OpenCPN zbudowana dla arm64;
- wymaga sprzętu: Raspberry Pi z MacArthur HAT, MAIANA, instrument 0183.

### 8. Klient Flutter
- aplikacja na bramce klienta: lista węzłów, mapa z kafli, nakładki,
  sterowanie; ten sam kod na iOS, Androida i web;
- powielanie ekranu przez osadzony strumień wybranego węzła;
- później: rdzeń w aplikacji przez FFI.

### 9. Synchronizacja map jako plików
- wspólne grupy map: manifest grupy (lista plików, rozmiary, skróty) jest
  zwykłym zsynchronizowanym obiektem; jedna grupa może być oznaczona jako
  domyślna;
- węzeł, któremu brakuje plików z grupy, prosi o nie inne węzły; pobieranie
  kawałkami, ze wznawianiem i sprawdzeniem skrótu, tylko szybkimi łączami IP
  (nigdy przez NMEA);
- pliki trafiają do katalogu zarządzanego przez wtyczkę, potem przebudowa
  biblioteki map (`UpdateChartDBInplace` / `ForceChartDBUpdate` w API wtyczek);
- same grupy map OpenCPN nie mają API dla wtyczek — zapis do konfiguracji
  wymaga restartu (kandydat do gałęzi core);
- mapy szyfrowane (o-charts oeSENC/oeRNC, S-63) są wyłączone z wymiany
  plików: bez licencji danego urządzenia plik jest bezużyteczny. Dla nich
  synchronizuje się tylko informacja, że zestaw należy do grupy.

### 10. Końcówka na mikrokontrolerze
- przykładowe urządzenie na jednym tanim układzie (np. RP2040 albo STM32)
  z tunelem N2K lub 0183: publikuje pomiar, reaguje na jedno zdarzenie;
- pomiar zajętości flash/RAM i ustalenie limitów dla protokołu końcówek;
- wariant z Wi-Fi (zenoh-pico albo bramka klienta) dla instalacji z wieloma
  urządzeniami.

## Ryzyka

| Ryzyko | Skutek | Zabezpieczenie |
|---|---|---|
| Zenoh nie przekazuje między sieciami tak, jak potrzeba | brak węzłów łączących | bramka w etapie 1; zapasowo port `sync_net` |
| Wątki Zenoh przy wyładowaniu wtyczki | awaria przy zamykaniu OpenCPN | test w etapie 1; rdzeń zamykany jawnie w `DeInit` |
| Nadawanie zdalnych danych na prawdziwą szynę | zdublowana pozycja/kurs dla autopilota | domyślnie wyłączone, włączane per szyna |
| Sterownik sieciowy N2K w OpenCPN blokuje GUI przy wysyłaniu | zacięcia interfejsu | limit pasma; kandydat do gałęzi core |
| Brak sprzętu do testów (HAT, AIS, plotery) | etapy 5 i 7 tylko na symulacji | podstawiona szyna; testy na łodzi osobno |
| Mapy S-57/CM93 niedostępne jako kafle | pełny klient pokazuje tylko MBTiles | powielanie ekranu; kandydat do gałęzi core |
| Protokół rozrasta się ponad możliwości małych układów | końcówki przestają się mieścić | osobny, wersjonowany podzbiór; kompilacja na `thumbv6m` w testach |
| Bramka klienta otwiera sieć na obce urządzenia | nieuprawnione sterowanie | token, domyślnie tylko odczyt |
