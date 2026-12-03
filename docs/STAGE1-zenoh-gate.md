# Etap 1: bramka dla Zenoh — wyniki (2026-11-30)

Zenoh 1.10.2. Narzędzie: `core/zgate` (węzeł publikujący i subskrybujący,
z raportem połączeń i przerw). Laboratorium: `core/zgate/netlab.sh` — trzy
nieuprzywilejowane przestrzenie nazw sieci na hoście Linux,
`a ──10.1.0.0/24── b ──10.2.0.0/24── c`, a i c nie widzą się wzajemnie.
Konfiguracje: `core/zgate/cfg/*.json5`.

| # | Scenariusz | Wynik |
|---|---|---|
| T1 | wszystkie węzły domyślne (`peer`) | A–B i B–C tak, A–C **nie** (brak przekazywania) |
| T2 | `routing/peer/mode=linkstate` | klucz nie istnieje w 1.10.2 |
| T3 | B `router`, A i C `peer` | A–C **nie** |
| T3b | B `router`, A i C `client` | A–C tak |
| T4 | wszystkie `router` + autoconnect do routerów (`router-mesh`) | A–C tak |
| T5 | B `peer` z osobnym regionem na interfejs (`gateway.south`) | A–C tak |
| T6 | B ograniczony do jednego interfejsu (`scouting.multicast.interface` + `#iface=` w `listen`) | B widzi tylko A; C odcięty |
| T7 | bez multicastu, A i C znają tylko adres B | wszyscy słyszą wszystkich |
| T8 | dwa łącza A–B, jedno wyłączone; ustawienia domyślne, 10 Hz | przerwa **20 s**, 199 komunikatów straconych |
| T9 | jak T8, `lease` 2 s | przerwa 12 s; B przez 10 s nie dostawał też danych od C (bez strat) |
| T10 | jak T8, `lease` 2 s, `open_timeout` 2 s, `max_links` 4 | przerwa **7,2 s**, 71 straconych |
| T11 | dwa węzły-routery na jednym hoście | znajdują się; 13 MB RSS, 7 wątków, CPU pomijalne |
| T12 | macOS–Linux wyłącznie przez Tailscale (jeden adres) | działa |
| T13 | załaduj–zamknij–wyładuj bibliotekę ×3 (macOS, Linux) | bez awarii; na Linuksie po zamknięciu sesji zostają 3 wątki Zenoh, bez zamknięcia przybywa ich z każdą rundą |

## Wnioski

1. **Przekazywanie między sieciami: tak**, ale nie w trybie domyślnym.
   Jednolita konfiguracja dla każdego węzła to `router-mesh` (T4): każdy
   węzeł jest routerem i łączy się ze wszystkim, co wykryje.
2. **Wykrywanie: tak** — multicast w LAN, a przez VPN wystarcza jeden znany
   adres i gossip (T7, T12).
3. **Wybór interfejsów: częściowo.** Natywnie „wszystkie" albo „jeden".
   Podzbiór kilku interfejsów wymaga reguł dostępu (`access_control` po
   interfejsach) albo własnego wykrywania z jawnymi `connect` — nie sprawdzone.
4. **Wiele dróg naraz: nie.** Między dwoma węzłami Zenoh używa jednego łącza;
   po jego zaniku jest przerwa 7–20 s ze stratą danych. Wtyczka 0.2 wysyła
   wszystkimi łączami jednocześnie i takiej przerwy nie ma.
5. **Osadzenie we wtyczce: tak.** Koszt jest mały, wyładowanie nie powoduje
   awarii; sesję trzeba zamykać jawnie.

## Decyzja

Zenoh przechodzi bramkę jako transport IP, z jednym warunkiem: odporność na
zanik łącza zapewnia drugi, równoległy transport — port obecnego `sync_net`
(multicast UDP na wszystkich interfejsach) — a rdzeń usuwa duplikaty między
transportami. Usuwanie duplikatów jest i tak potrzebne dla wirtualnej szyny
NMEA, więc to nie jest dodatkowy mechanizm.

Otwarte: podzbiór interfejsów (pkt 3), zachowanie łańcucha dłuższego niż trzy
węzły, zenoh-pico jako klient węzła-routera.
