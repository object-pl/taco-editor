# Taco: specyfikacja (wersja robocza 0.1)

Taco (`taco-editor`) to rozproszony edytor kodu napisany w całości w Rust. Działa na komputerze z Windows, na tablecie z Androidem (APK) i w przeglądarce (Firefox, Chrome). Wszystkie maszyny użytkownika tworzą jedną pulę mocy obliczeniowej: sesja przechodzi między urządzeniami w tym samym stanie, a build, testy, LSP i agenci działają na tej maszynie, która w danej chwili najlepiej się do tego nadaje. Maszyny ustalają podział pracy między sobą.

Taco nie wymaga konta ani chmury dostawcy. Jedynym wspólnym punktem jest zdalne repozytorium gita, które użytkownik już ma.

Dokument opisuje decyzje podjęte w rozmowie projektowej z 30 listopada 2026. Kwestie nierozstrzygnięte są zebrane w sekcji 17.

## 1. Zasady nadrzędne

1. Urządzenie, przy którym siedzi użytkownik, jest oknem na całość. Funkcja, która działa tylko lokalnie i nie da się jej przenieść ani wykonać zdalnie, jest wyjątkiem i wymaga uzasadnienia w specyfikacji.
2. Sesja jednego użytkownika nigdy się nie rozjeżdża. Każda sytuacja, w której mogłaby się rozjechać, kończy się zwykłą gałęzią gita.
3. Repozytorium gita i relay są niezaufane. Integralność i poufność zapewnia kryptografia, a nie uprawnienia na serwerze.
4. Kod objęty polityką projektu (np. kod klienta) wykonuje się wyłącznie na maszynach, na które ta polityka pozwala. Żadne ustawienie użytkownika tego nie obchodzi.
5. Cały kod jest w Rust. Kod JS jest dopuszczalny tylko jako cienka warstwa wymagana przez przeglądarkę (ładowanie WASM, ukryty element do wprowadzania tekstu, lustro dostępności).
6. Klasyczne wzorce projektowe z katalogu https://refactoring.guru/design-patterns tam, gdzie istnieje realna zmienność. Architektura portów i adapterów: rdzeń definiuje traity, platformy i usługi zewnętrzne są adapterami w osobnych crate'ach.
7. Dostępność dla czytników ekranu jest wymaganiem od pierwszej wersji.

## 2. Platformy i kolejność

Etap 1 obejmuje:

| Platforma | Rola | Renderowanie | Dostępność |
|---|---|---|---|
| Windows (desktop) | edytor i węzeł obliczeniowy | wgpu, DirectX 12 (Vulkan jako alternatywa) | AccessKit, UI Automation |
| Android (APK, priorytet: tablet z klawiaturą) | edytor, lekki węzeł bez wykonywania buildów | wgpu, Vulkan (GLES jako fallback) | AccessKit, TalkBack |
| Przeglądarka (Firefox, Chrome, desktop i Android) | tylko klient, bez wykonywania | wgpu, WebGL2 jako baza, WebGPU opcjonalnie | lustro ARIA w DOM |
| Linux (headless) | węzeł obliczeniowy bez UI | brak | brak |

WebGL2 jest bazowym backendem w przeglądarce. Według stanu z listopada 2026 Firefox nie udostępnia WebGPU w wersji stabilnej na Linuksie ani na Androidzie, a Chrome na Androidzie nie wspiera jeszcze GPU Samsung Xclipse.

Etap późniejszy: Linux i macOS jako desktop z UI, iOS i iPadOS.

## 3. Struktura projektu

Rustaco pozostaje osobnym projektem i modułem do wyświetlania i edycji tekstu. Taco korzysta z niego jak z biblioteki i nie rozbudowuje go o funkcje spoza tego zakresu.

| Crate | Zawartość | Główny wzorzec |
|---|---|---|
| `rustaco-*` | model tekstu, widok, składnia, LSP, diff (istniejące) | |
| `taco-ui` | widgety, layout (taffy), tekst (cosmic-text lub parley), scena, drzewo dostępności | Composite, Flyweight |
| `taco-render` | backendy renderowania na wgpu | Bridge |
| `taco-platform` | trait `Platform`: okna, wejście, IME, schowek, dostępność, obserwator plików, PTY | Abstract Factory |
| `taco-platform-desktop`, `-android`, `-web` | implementacje `Platform` | Adapter |
| `taco-app` | aplikacja edytora: workspace'y, panele, paleta komend, panel agentów | Mediator |
| `taco-session` | model sesji, lease, migawki, port `SessionStore` i adapter gita (gix) | State, Memento |
| `taco-node` | demon węzła: zdolności, licytacja, wykonywanie zadań, usługi długotrwałe | Strategy, Chain of Responsibility |
| `taco-exec` | model zadania, PTY i ConPTY, strumienie wyjścia, zdarzenia testów | Command |
| `taco-agents` | adapter ACP, skrzynka zgód | Adapter, Observer |
| `taco-net` | transport iroh, katalog peerów, wybór drogi połączenia | Strategy, Decorator, Proxy |
| `taco-identity` | klucze, grupa urządzeń, kod odzyskiwania, podpisy, szyfrowanie | |
| `taco-policy` | twarde ograniczenia, polityki projektów, etykiety maszyn | Chain of Responsibility |

Ten sam binarny węzeł (`taco-node`) działa na każdej maszynie. Role (runner, host agentów, posiadacz sesji) wynikają z licytacji, a nie z instalacji.

## 4. Rustaco: granica modułu i wymagane zmiany

Rustaco odpowiada za to, co jest rysowane w tekście: przebiegi tekstu, kursory, zaznaczenia, zwinięcia, podkreślenia diagnostyk, inlay hints, tekst podpowiedzi od agenta, podświetlenia. Elementy rysowane nad tekstem (lista podpowiedzi, karta hover, okno wyszukiwania, menu akcji, podgląd referencji, pole zmiany nazwy) przechodzą do `taco-ui`. Rustaco wystawia dla nich stan i pozycje zakotwiczenia.

Zmiany w Rustaco wymagane przez Taco:

- backend traita `Painter` rysujący na scenie `taco-ui`, który w Taco zastępuje backendy WebGL2 i rysowanie programowe;
- przyjmowanie znormalizowanych zdarzeń wejścia z warstwy `Platform` zamiast zdarzeń DOM i winit;
- logika obsługi wejścia (kontekst keymapy, ruch o stronę i w pionie, IME, liczenie kliknięć, zaznaczanie przeciąganiem, odsłanianie kursora po edycji) jako opublikowana biblioteka; dziś siedzi w `rustaco-desktop` i spike Taco musiał ją skopiować;
- kolory motywu i tabela stylów dostępne bez funkcji `engine` (bez kompilowania tree-sitter);
- obsługa dotyku i klawiatury ekranowej: zaznaczanie palcem z uchwytami, przewijanie z inercją, rząd klawiszy programistycznych. Decyzja D4 z ROADMAP Rustaco (dotyk poza zakresem) zostaje odwrócona;
- węzły dostępności dla obszaru tekstu: bieżąca linia, zaznaczenie, najbliższy kontekst, diagnostyka pod kursorem;
- aktualizacja dokumentacji: `ARCHITECTURE.md` opisuje crate'y jako v0 i wymienia jako brakujące funkcje, które już działają; `ROADMAP.md` podaje nieaktualny stan publikacji na npm; wersję `0.0.0-stage` na npm należy oznaczyć jako przestarzałą.

Istniejący frontend webowy Rustaco (paczka npm `rustaco`) zostaje dla użytkowników samego komponentu. Taco z niego nie korzysta.

## 5. taco-ui

`taco-ui` to framework UI zbudowany tylko na potrzeby edytora. Kod GPUI (Apache-2.0) służy jako wzorzec do czytania, a nie zależność. Fragmenty skopiowane z GPUI zachowują informację o licencji i plik NOTICE. Z pozostałych crate'ów repozytorium Zeda (licencja GPL) nie wolno przenosić kodu.

Elementy przejęte jako idee z GPUI: granica `Platform`, model stanu oparty na encjach i kontekstach, akcje i keymapy zależne od ścieżki fokusu, scena z prymitywami grupowanymi w batche i atlas glifów.

Zależności: wgpu (renderowanie), taffy (layout), cosmic-text lub parley (shaping i układ tekstu), winit z `android-activity` (okna na Windows i Androidzie), AccessKit (dostępność). Na Androidzie aplikacja używa GameActivity z GameTextInput, bo NativeActivity słabo obsługuje klawiaturę ekranową i IME.

Zakres widgetów: panele i podziały, zakładki, drzewo plików, listy wirtualizowane, popupy zakotwiczone do tekstu, pola wprowadzania, siatka terminala, panel agentów, widok diffu.

Budżet pamięci: zużycie pamięci przez UI nie rośnie z liczbą podłączonych workspace'ów. Nieaktywny workspace utrzymuje w UI tylko strumień statusu, bez modeli plików i bez LSP.

### 5.1 Dostępność

- Każdy widget emituje węzeł dostępności. Widget bez węzła nie przechodzi review ani testów.
- Każda akcja jest osiągalna z klawiatury.
- Listy podpowiedzi i menu ogłaszają aktywny element.
- Zmiany statusu agentów i prośby o zgodę są regionami live z konfigurowalnym poziomem szczegółowości.
- Diff jest dostępny jako sekwencja zmian z nawigacją (dodano, usunięto, zmieniono), a nie tylko jako kolorowe tło.
- Tryb wysokiego kontrastu (motyw Rustaco z kontrastem 7:1) i ograniczenie animacji.
- W przeglądarce `taco-platform-web` odwzorowuje drzewo dostępności jako ukryte drzewo DOM z ARIA, bo AccessKit nie ma adaptera webowego.

Testy: automatyczne asercje na drzewie dostępności w CI oraz test ręczny przed każdym wydaniem z NVDA i Narratorem (Windows), TalkBack (Android) i NVDA z Firefoksem i Chrome (przeglądarka), najlepiej z udziałem osoby korzystającej z czytnika na co dzień.

## 6. Model sesji

Sesja to stan pracy jednego użytkownika w jednym repozytorium: treść plików łącznie z niezapisanymi buforami, otwarte zakładki, układ paneli, kursory, zaznaczenia, przewinięcie, zwinięcia. W danej chwili sesję edytuje dokładnie jedno urządzenie, posiadacz lease. Inne urządzenie przejmuje sesję tak, jak nowe połączenie RDP przejmuje pulpit.

### 6.1 Referencje w gicie

Stan sesji leży w ukrytych referencjach zdalnego repozytorium, w przestrzeni grupy urządzeń (`<grupa>` to identyfikator grupy, klucz publiczny odzyskiwania zapisany szesnastkowo):

| Referencja | Zawartość |
|---|---|
| `refs/taco/<grupa>/lease` | ID urządzenia, numer generacji, czas, podpis |
| `refs/taco/<grupa>/wip/<gałąź>` | łańcuch migawek: commit z pełnym stanem katalogu roboczego i niezapisanymi buforami, rodzicem jest poprzednia migawka lub `HEAD` |
| `refs/taco/<grupa>/session` | stan UI jako JSON z odwołaniem do migawki, szyfrowany do kluczy urządzeń grupy |
| `refs/taco/<grupa>/peers` | podpisana lista urządzeń grupy z ich adresami iroh, zaszyfrowana (age) do urządzeń grupy |
| `refs/taco/<grupa>/members` | listy członków podpisane kluczem odzyskiwania, jawne (identyfikatory urządzeń, bez nazw i adresów); każdy węzeł scala je ze swoimi i zapisuje sumę |

Prawdziwy commit użytkownika zeruje łańcuch migawek na nowym `HEAD`. Gałęzie i historia projektu pozostają bez zmian.

Migawka powstaje po przerwie w pisaniu (domyślnie 1,5 s) oraz przy uśpieniu, zamknięciu okna, utracie fokusu i, na Androidzie, przy `onPause`. Push odbywa się w tle, a bez sieci czeka w kolejce. Migawka zapisuje tylko zmienione pliki.

Pliki ignorowane przez `.gitignore` nie są synchronizowane. Historia undo nie przechodzi między urządzeniami w etapie 1.

### 6.2 Lease

Każdy zapis migawki i sesji idzie razem z lease jednym atomowym pushem z warunkiem (`git push --atomic` z `--force-with-lease=<ref>:<oczekiwana wartość>`). Serwer przyjmuje zapis tylko wtedy, gdy lease nadal wskazuje na pushujące urządzenie.

Wynik pushu ocenia się w całości: dowolna linia `ng` albo niezerowy kod wyjścia oznacza, że nie zmieniła się żadna referencja. Statusów poszczególnych referencji nie wolno czytać osobno, bo GitHub przy odrzuconym pushu atomowym zgłasza `ok` także dla referencji, którą wycofał.

Stany lease (wzorzec State): zwolniony, trzymany, odcięty, rozwidlony.

Przebieg przejęcia:

1. Posiadacz przy zamknięciu lub uśpieniu zapisuje migawkę i zwalnia lease jednym atomowym pushem.
2. Nowe urządzenie pobiera stan, przejmuje lease i odtwarza sesję.
3. Jeśli lease nie został zwolniony, nowe urządzenie pokazuje, gdzie sesja jest aktywna i od kiedy, oraz czas ostatniej migawki. Użytkownik wybiera: czekaj albo przejmij. Przejęcie podbija generację.
4. Odcięte urządzenie po powrocie do sieci dostaje odrzucony push, przechodzi w tryb tylko do odczytu i zapisuje niewypchniętą pracę jako zwykłą gałąź `fork/<urządzenie>-<data>`.

Przejęcie wymaga chwili łączności. Urządzenie, które nie może przejąć lease (brak sieci, sesja aktywna gdzie indziej), proponuje pracę na rozwidleniu: tworzy gałąź `fork/<urządzenie>-<data>` od ostatniej znanej migawki. Scalanie rozwidleń odbywa się zwykłym mergem, rebase'em lub PR-em, z widokiem diffu Rustaco.

Posiadacz lease pracuje offline bez ograniczeń.

### 6.3 Gdzie leży sesja

- Jeśli użytkownik jest jedynym piszącym w repozytorium, referencje sesji leżą w nim.
- Jeśli w repozytorium piszą inne osoby, referencje sesji leżą w osobnym, prywatnym repozytorium sesji użytkownika (np. prywatny fork). Aplikacja proponuje jego utworzenie przy pierwszym uruchomieniu w takim repozytorium. Powód: współpracownik z prawem zapisu może usunąć cudze referencje, a kryptografia przed tym nie chroni.
- Migawki w etapie 1 nie są szyfrowane i dlatego nie trafiają do repozytoriów, w których piszą inni.

Dostęp do magazynu sesji przechodzi przez port `SessionStore` (odczyt, zapis warunkowy, lista). Adapter gita jest domyślny. Inne adaptery, np. magazyn zgodny z S3 z zapisem warunkowym, są możliwe później.

### 6.4 Rodzaje sesji

- Sesja na urządzeniu: lease wędruje między urządzeniami, praca offline jest możliwa. Domyślna dla edycji przez użytkownika.
- Sesja na węźle: sesję trzyma węzeł, a urządzenia są jego klientami. Edycje klientów przechodzą przez węzeł. Tego rodzaju są sesje agentów i sesje otwierane w przeglądarce, która nie ma lokalnego gita.

## 7. Węzły i pula mocy obliczeniowej

Każda maszyna w grupie uruchamia `taco-node`. Węzeł ogłasza swoje zdolności (system, architektura, rdzenie, pamięć, toolchainy, zasilanie, etykiety) i bieżące obciążenie przez gossip w grupie.

### 7.1 Licytacja

Przydział pracy działa według Contract Net Protocol:

1. Zlecający ogłasza zadanie: ID migawki, wymagania, pilność.
2. Węzły, które przechodzą filtr, składają oferty z szacowanym czasem wykonania.
3. Zlecający wybiera ofertę i wysyła zadanie.

Decyduje zawsze jeden zlecający, więc licytacja nie potrzebuje lidera ani konsensusu.

Faza filtru (łańcuch filtrów) odrzuca węzły, które nie mogą wykonać zadania: polityka projektu, etykiety maszyn, przypięcie, wymagany system i toolchain, wykluczenia rodzajów pracy (sekcja 7.2), reguły maszyny (np. „tylko na zasilaniu”, „nie budź”).

Faza oceny (wymienna strategia) liczy wynik z czynników: ciepły cache dla repozytorium (zbudowany `target/`), moc i obciążenie, zasilanie, koszt transferu danych, przewidywana dostępność. Ciepły cache ma domyślnie największą wagę.

### 7.2 Ustawienia użytkownika

- Przypięcie zadania lub usługi do maszyny, jednorazowe albo stałe. Jeśli przypięta maszyna jest niedostępna, system pyta, zamiast wybrać inną.
- Wykluczenie maszyny z rodzajów pracy: maszyna nie przyjmuje zadań lub usług wskazanego rodzaju (np. laptop bez buildów i testów, desktop bez agentów, serwer bez LSP). Rodzaje odpowiadają sekcji 7.3: build, testy, formatowanie, agenci, LSP. Wykluczenie może dotyczyć wszystkich projektów albo jednego projektu i działa w fazie filtru, więc wykluczona maszyna nie składa oferty. Przypięcie zadania do maszyny, która ten rodzaj wyklucza, jest odrzucane z komunikatem. Widok „dlaczego tutaj” pokazuje wykluczenie jako powód odpadnięcia.
- Profile licytacji: najszybciej, oszczędzaj baterię, tylko maszyny stacjonarne. Wagi są dostępne w ustawieniach zaawansowanych.
- Poziomy ustawień: grupa, maszyna, projekt. Bardziej szczegółowy poziom wygrywa. Ustawienia synchronizują się w grupie i są podpisane.
- Ustawienia działają wyłącznie w granicach twardych reguł polityki projektu. Przypięcie łamiące politykę jest odrzucane z komunikatem.
- Widok „dlaczego tutaj” przy każdym zadaniu: kto złożył ofertę, kto odpadł na filtrze i z jakiego powodu, jak wypadła ocena.

### 7.3 Rodzaje pracy

- Zadania krótkie (build, testy, formatowanie): licytacja przy każdym zleceniu. Zadanie działa na niezmiennej migawce, więc jest idempotentne. Gdy węzeł zniknie, zlecający ogłasza zadanie ponownie.
- Usługi długotrwałe (agenci, LSP): umieszczane raz przy starcie. LSP domyślnie działa na urządzeniu z edytorem. W przeglądarce i na słabym urządzeniu LSP działa na węźle. Przenoszenie działających usług między węzłami jest poza etapem 1.

Bez sieci pula zawęża się do jednego urządzenia. Na tablecie z Androidem w etapie 1 oznacza to edycję i nawigację bez buildów i testów.

## 8. Zdalne wykonanie

Zadanie zlecone na innym węźle zachowuje się dla zlecającego jak lokalne.

- Węzeł wykonujący pobiera migawkę o podanym ID z repozytorium sesji lub bezpośrednio od zlecającego przez P2P.
- Węzeł utrzymuje ciepły worktree per sesja i trwały katalog `target/` z sccache. Nowa migawka jest nakładana jako diff.
- Do zlecającego wracają: strumień terminala przez PTY (na Windows ConPTY) z Ctrl+C i kodem wyjścia, zdarzenia testów z wyjścia strukturalnego (JSON z `cargo test`, JUnit), diagnostyki kompilatora ze ścieżkami przepisanymi na ścieżki workspace'u, wskazane artefakty.
- Węzeł wykonujący nigdy nie pisze do referencji sesji. Pliki wygenerowane przez zadanie wracają jako wynik, a posiadacz lease stosuje je jako własną edycję.
- Środowisko jest opisane w repozytorium: `rust-toolchain.toml` i `mise.toml` w etapie 1, devcontainer i Nix później.
- Przekierowanie portów: serwer uruchomiony przez zadanie na węźle jest osiągalny na urządzeniu zlecającym.
- Przejęcie sesji przez inne urządzenie anuluje zadania poprzedniego posiadacza albo przekazuje ich strumienie nowemu.
- UI pokazuje przy zadaniu, gdzie się wykonało (np. „testy: biurko, 4 s”).

Zdalne debugowanie przez DAP jest poza etapem 1.

## 9. Agenci

Agenci działają jako usługi na węzłach, nie w UI. Działają dalej po zamknięciu edytora, a użytkownik podłącza się do nich z dowolnego urządzenia.

- Protokół: Agent Client Protocol (ACP) w wersji 1, z warstwą pozwalającą przejść na wersję 2 (draft z lipca 2026, sygnalizacja bezczynności i aktualizacje poza turami). Węzeł uruchamia agenta jako proces ACP i przekazuje jego zdarzenia do UI. Obsługiwani są agenci z rejestru ACP, m.in. Claude Code (przez adapter), Codex i Gemini CLI.
- Każdy agent pracuje w sesji na węźle, we własnym worktree i na własnej gałęzi `agent/<nazwa>`. Kilku agentów w jednym repozytorium nie dzieli plików roboczych.
- Panel agentów pokazuje wszystkie sesje agentów ze wszystkich węzłów: repozytorium, węzeł, status (pracuje, czeka na zgodę, bezczynny, błąd), bieżące zadanie, zmienione pliki, zużycie tokenów i koszt.
- Skrzynka zgód zbiera prośby o uprawnienia od wszystkich agentów w jednym miejscu. Prośbę obsługuje najpierw polityka automatyczna, potem użytkownik. Zgody zatwierdza się tylko z urządzeń grupy właściciela sesji.
- Przegląd zmian agenta odbywa się w widoku diffu, z możliwością przyjęcia lub odrzucenia.
- Prośba o zgodę wysyła powiadomienie na pozostałe urządzenia grupy.
- Komendy agentów (build, testy) przechodzą przez licytację jak zadania użytkownika.

A2A (komunikacja między agentami) jest poza etapem 1.

## 10. Sieć

- Połączenia między węzłami i urządzeniami idą przez iroh: adresowanie kluczem publicznym, hole punching przez NAT, relay jako droga awaryjna. Połączenia są szyfrowane end-to-end.
- Przeglądarka łączy się zawsze przez relay, bo nie może wysyłać pakietów UDP na dowolne adresy.
- Domyślnie używane są publiczne relaye iroh. Użytkownik lub firma może wskazać własny relay (jedna binarka). Instalacja firmowa, która przetwarza kod klientów, używa własnego relaya.
- Katalog peerów leży w `refs/taco/<grupa>/peers`, zaszyfrowany (age) do urządzeń grupy; podpisy rekordów są w środku i sprawdzane po odszyfrowaniu. Repozytorium pełni rolę punktu spotkań, bez osobnego serwera odkrywania.
- Git między węzłami: węzeł wykonujący może pobrać obiekty migawki bezpośrednio od zlecającego.
- Droga połączenia (bezpośrednio, przez relay) jest wymienną strategią. Szyfrowanie, kompresja, ponowne łączenie i logowanie są dekoratorami transportu. Zdalny węzeł jest dla UI proxy tego samego traita `Workspace` co węzeł lokalny.
- Android nie nasłuchuje w tle. Tablet inicjuje połączenia i w etapie 1 nie wykonuje pracy dla innych.

## 11. Tożsamość i bezpieczeństwo

### 11.1 Grupa urządzeń zamiast konta

- Pierwsze urządzenie tworzy grupę: generuje kod odzyskiwania (12 angielskich słów z listy BIP-39) i pokazuje go raz. W edytorze robi to okno "Recovery code of the new group", które "Pair a device" otwiera na urządzeniu bez grupy, w trayu okno polecenia "Create a group on this device", a `taco-node init` wypisuje kod tylko na terminal albo zapisuje go do nowego pliku z prawami 0600 (`--recovery-code-file PLIK`, plik powstaje przed grupą; na Windows ta opcja jest odrzucana i kod idzie tylko na terminal). Z kodu wynika klucz odzyskiwania, a jego klucz publiczny jest identyfikatorem grupy. Żadne urządzenie nie przechowuje kodu ani klucza. Innych kluczy użytkownik nie widzi.
- Kolejne urządzenie dołącza przez zeskanowanie kodu QR z dowolnego urządzenia grupy, które nie jest przeglądarką. To urządzenie podpisuje swoim kluczem urządzenia wpis `Add` nowego urządzenia; `taco-node enroll` robi to samo na każdym takim członku.
- Lista członków jest dokumentem podpisanym kluczem odzyskiwania. Między dwoma użyciami kodu dochodzą do niej urządzenia z wpisów `Add`. Klucz urządzenia jest jednocześnie jego identyfikatorem w iroh. Urządzenie zmienia własną nazwę rekordem podpisanym własnym kluczem, bez kodu.
- Zgubione urządzenie usuwa się kodem odzyskiwania z dowolnego innego urządzenia, które nie jest przeglądarką. Nie ma unieważnień podpisanych kluczami urządzeń: usunięcie jest nową listą członków (kolejną epoką) podpisaną kluczem odzyskiwania. Węzły przyjmują połączenie tylko od członków, a lease trzymany przez usunięte urządzenie traci ważność.
- Usuwanie: w panelu Group zaznacza się wiersz urządzenia i wybiera "Remove {nazwa} from group..." (przycisk nazywa urządzenie, np. "Remove tablet from group..."; w palecie "Group: Remove the selected device from the group"), na węźle bez okna `taco-node group remove NAZWA|ID [--only] [--yes] [--recovery-code-stdin]`, które czyta kod bez echa. Okno wymienia usuwane urządzenie i zaznaczone urządzenia, które dodało tylko ono, wyróżnia urządzenia dodane od ostatniej listy podpisanej kodem, ostrzega, gdy to urządzenie nie słyszało grupy od tygodnia, i przyjmuje kod w ukrytym polu. `taco-node group list` wypisuje członków, a po nich wiersz "Removed with the recovery code:" i każde usunięte urządzenie z datą; panel pokazuje tylko członków. Lista podpisana kodem rozchodzi się w hello i przez `refs/taco/<grupa>/members` na zdalnym repozytorium. Węzeł, który ją ma, od razu zamyka otwarte połączenia usuniętego klucza, nic mu nie wysyła i szyfruje listę adresów już tylko do pozostałych urządzeń. Własnego urządzenia się nie usuwa, tylko opuszcza grupę ("Leave this group"). Tray nie ma listy urządzeń, więc nie ma tam tej akcji. Przeglądarka nie przyjmuje kodu i nie pokazuje przycisku usuwania.
- Usunięte urządzenie zachowuje to, co dostało wcześniej (odszyfrowane dokumenty sesji i listy adresów), ale nie trzyma niczego, co zmienia skład grupy. Wraca tylko z nowym kluczem urządzenia, przez ponowne parowanie. Maszyna, która paruje się ponownie, dostaje nowy klucz i dołącza jako nowe urządzenie; okno parowania podaje wcześniejszy wpis tej samej maszyny, a ten wpis zostaje w grupie, dopóki kod go nie usunie. Dopóki kod nie zostanie użyty, skradzione urządzenie jest członkiem i może dodawać własne klucze. Szczegóły w `docs/security.md`, "Membership signed by device keys and the recovery key".
- Kod odzyskiwania służy tylko do usuwania urządzeń i nie odtwarza stanu. Bez kodu grupa działa dalej, ale żadnego urządzenia nie da się z niej usunąć; wyjściem jest wtedy nowa grupa. Kod źródłowy żyje w gicie, więc utrata wszystkich urządzeń oznacza utratę stanu sesji i niewypchniętych migawek, a nie kodu źródłowego. Użytkownik tworzy wtedy nową grupę. Grupy z wersji sprzed rundy dziesiątej (katalog z `group.key`) nie są przenoszone i trzeba je utworzyć od nowa.

### 11.2 Ochrona danych w repozytorium

- Lease, migawki, stan sesji i lista peerów są podpisane kluczem urządzenia. Wpisy bez podpisu albo z podpisem spoza listy urządzeń grupy są ignorowane.
- Stan sesji jest szyfrowany do kluczy urządzeń grupy (format age).
- Repozytorium może zgubić lub usunąć dane, ale nie może ich sfałszować. Usunięcie referencji przez współpracownika to atak typu odmowa usługi, przed którym chroni prywatne repozytorium sesji (sekcja 6.3).

### 11.3 Polityki projektu

Plik `.taco/policy.toml` na chronionej gałęzi określa twarde reguły, np. „wykonywanie tylko na maszynach z etykietą `firmowa`”. Maszyny mają etykiety nadawane przez właściciela (firmowa, prywatna, na baterii). Zmiana polityki przechodzi przez review jak zmiana kodu.

### 11.4 Szyfrowanie między maszynami

Każda droga, którą bajty opuszczają maszynę, jest szyfrowana i uwierzytelniona: połączenia iroh (QUIC/TLS, klucz urządzenia sprawdzany względem podpisanej listy), parowanie przez relay i w sieci lokalnej naraz (w obu ramki zapieczętowane kluczem z tokenu w kodzie QR; przez relay dodatkowo QUIC do punktu końcowego, który kod wskazuje), zdalne repozytorium sesji (tylko `https`, `ssh` albo adres pętli zwrotnej). Co dokładnie chroni którą drogę, czego nie chroni i jakim testem to sprawdzono: `docs/security.md`.

## 12. Zespół (etap 2)

Członkowie zespołu to osoby zaufane. Udostępnianie mocy obliczeniowej osobom spoza zespołu nie jest planowane.

- Zespół to podpisana lista grup urządzeń członków. Właściciel zespołu dodaje osoby zaproszeniem (kod QR lub link) i usuwa je przy odejściu. Lista może leżeć we wspólnym repozytorium zespołu.
- Udostępnienie dotyczy konkretnych maszyn i ma zakres: limit zasobów, godziny, czas trwania. Można je odwołać w każdej chwili.
- Praca właściciela maszyny wywłaszcza zadania zespołu.
- Izolacja chroni przed pomyłkami: osobny użytkownik systemowy i kontener z limitami zasobów (Linux). Pliki, klucze i sesje właściciela są niedostępne dla zadań zespołu. Dostęp do sieci jest dozwolony.
- Wyniki z maszyn zespołu są traktowane jak własne. Oznaczenie miejsca wykonania służy debugowaniu.
- Maszyna prywatna członka zespołu ma etykietę `prywatna` i odpada na filtrze polityki projektu, który tego wymaga.
- Bez rozliczeń i kredytów.

## 13. Wzorce projektowe

| Wzorzec | Zastosowanie w Taco |
|---|---|
| [Adapter](https://refactoring.guru/design-patterns/adapter) | platformy, agenci ACP, AccessKit, gix, klienci LSP |
| [Bridge](https://refactoring.guru/design-patterns/bridge) | widgety `taco-ui` i backendy renderowania; `Painter` w Rustaco |
| [Abstract Factory](https://refactoring.guru/design-patterns/abstract-factory) | spójny zestaw usług platformy |
| [Proxy](https://refactoring.guru/design-patterns/proxy) | zdalny węzeł jako `Workspace`; leniwe ładowanie nieaktywnych workspace'ów |
| [Facade](https://refactoring.guru/design-patterns/facade) | API węzła dla UI |
| [Decorator](https://refactoring.guru/design-patterns/decorator) | warstwy transportu |
| [Composite](https://refactoring.guru/design-patterns/composite) | drzewo widgetów i drzewo dostępności |
| [Flyweight](https://refactoring.guru/design-patterns/flyweight) | atlas glifów, style |
| [Command](https://refactoring.guru/design-patterns/command) | komendy edytora, zadania wysyłane na węzły |
| [Memento](https://refactoring.guru/design-patterns/memento) | migawka stanu sesji |
| [State](https://refactoring.guru/design-patterns/state) | lease, status agenta, stan połączenia |
| [Strategy](https://refactoring.guru/design-patterns/strategy) | ocena ofert, droga połączenia, polityka migawek, algorytm diffu |
| [Observer](https://refactoring.guru/design-patterns/observer) | strumienie zdarzeń modelu, agentów i zadań |
| [Mediator](https://refactoring.guru/design-patterns/mediator) | koordynator sesji w `taco-app` |
| [Chain of Responsibility](https://refactoring.guru/design-patterns/chain-of-responsibility) | skróty wzdłuż ścieżki fokusu, filtry licytacji, obsługa zgód |
| [Builder](https://refactoring.guru/design-patterns/builder) | konfiguracja sesji, węzła i elementów UI |

Reguły dla Rust:

- Wzorce oparte na dziedziczeniu realizuje się kompozycją i traitami. Template Method to trait z domyślnymi metodami.
- Singleton jest zakazany. Zależności przekazuje się jawnie przez kontekst.
- Observer realizuje się kanałami i wersjonowanymi logami zmian (jak `changes_since` w Rustaco), a nie callbackami.
- Wzorzec wprowadza się tam, gdzie istnieją co najmniej dwie implementacje albo druga jest zaplanowana w tej specyfikacji. Pytanie w review: ile implementacji ma ten trait.

## 14. Licencje

- Licencja Taco: MIT, jak Rustaco.
- Zależności według listy dozwolonych licencji Rustaco, egzekwowanej przez `cargo-deny`.
- GPUI (Apache-2.0) jako wzorzec. Kopiowane fragmenty z informacją o licencji i NOTICE.
- Kod z pozostałych crate'ów Zeda i z Zdroida (GPL) nie trafia do Taco. Wolno korzystać z opisanych tam pomysłów i obejść platformowych.

## 15. Etapy

Etap 1, własne urządzenia:

- `taco-ui` z `taco-platform-desktop`, `-android`, `-web` i dostępnością;
- Rustaco zintegrowane jako element `taco-ui`, z obsługą dotyku;
- sesja z lease i migawkami w gicie, rozwidlenia jako gałęzie;
- grupa urządzeń, parowanie kodem QR, podpisy, szyfrowanie stanu sesji;
- `taco-node` na Windows i Linuksie z licytacją zadań krótkich;
- zdalne wykonanie buildów i testów;
- agenci przez ACP, panel agentów, skrzynka zgód;
- sieć przez iroh z publicznym lub własnym relayem.

Etap 2: zespół (sekcja 12), przenoszenie agentów między węzłami przez wznawianie sesji ACP, zdalne DAP.

Później: Linux i macOS z UI, iOS, historia undo w sesji, szyfrowane migawki we wspólnych repozytoriach, inne adaptery `SessionStore`, wykonywanie buildów na Androidzie, A2A.

Pierwsze zadanie przed implementacją: spike sprawdzający na tablecie z Androidem dotyk, klawiaturę ekranową i IME w `taco-platform-android` z Rustaco jako elementem `taco-ui`, oraz atomowy push do własnej przestrzeni referencji na Forgejo.

## 16. Poza zakresem

- Konto, logowanie i chmura dostawcy.
- Udostępnianie mocy obliczeniowej osobom spoza zespołu.
- Rozliczenia za moc obliczeniową.
- Współbieżna edycja jednej sesji przez wiele osób (CRDT).
- Blockchain jako magazyn stanu lub katalog tożsamości.

## 17. Kwestie otwarte

1. Czy serwery gita przyjmują atomowe pushe z `--force-with-lease` do przestrzeni `refs/taco/`. GitHub: tak, sprawdzone 2026-11-30 (tworzenie, warunkowa zmiana, odrzucenie przy złej wartości bez zmiany żadnej referencji, nadpisanie bez fast-forward, pobranie, usunięcie; zwykły `clone` i `fetch` referencji `refs/taco/` nie pobierają). Forgejo 16.0.5: tak, te same przypadki, sprawdzone tego samego dnia; przy odrzuconym pushu atomowym zgłasza `ng` dla wszystkich referencji. Sprawdzono tylko jako administrator, nie jako zwykły współpracownik. GitLab: do sprawdzenia.
2. Wybór między cosmic-text a parley.
3. Stan wsparcia IME i klawiatury ekranowej w winit z GameActivity na urządzeniach Samsung. Spike z 30 listopada 2026 na Galaxy Tab A9+ (Android 16, Adreno 619, Vulkan): winit 0.30 gubi zdarzenia tekstowe GameActivity, więc tekst czyta się z bufora IME (`text_input_state`) i stosuje różnicę względem poprzedniego odczytu; zapisu do bufora należy unikać, bo dociera do IME z opóźnieniem i powoduje podwójne litery. Pole musi zgłaszać tekst wielolinijkowy bez klawisza akcji, inaczej klawiatura nie ma Entera. Pisanie, Enter, Backspace, podpowiedzi i znaki diakrytyczne działają. Otwarte: synchronizacja kursora edytora z buforem IME, wcięcia pod paskiem statusu, klawiatura fizyczna.
4. Izolacja zadań zespołu na węzłach z Windows (etap 2).
5. Warunki użycia publicznych relayów iroh przy większej liczbie użytkowników.
6. Dalsze utrzymanie frontendu webowego Rustaco w JS.
