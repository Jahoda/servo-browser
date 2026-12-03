# Servo Browser

Minimalistický webový prohlížeč postavený na enginu [Servo](https://servo.org) (crate `servo` 0.8 z crates.io) s nativním rozhraním pro macOS ve stylu Liquid Glass. Okno obstarává [winit](https://github.com/rust-windowing/winit), ovládací prvky jsou nativní AppKit přes [objc2](https://github.com/madsmtm/objc2).

Rozhraní funguje jen na macOS 26 a novějším, protože používá `NSGlassEffectView`.

## Stažení

Podepsané a notarisované DMG pro Mac s Apple Silicon a macOS 26 je v [Releases](https://github.com/Jahoda/servo-browser/releases/latest). Je to experiment: Servo je ve versi 0.8 a řada webů v něm nefunguje správně.

## Spuštění

```bash
cargo run -- servo.org
```

Bez argumentu se otevře prázdný panel s kurzorem v adresním řádku. Do řádku jde napsat URL, doménu nebo hledaný výraz (hledá se přes DuckDuckGo).

Závislosti (Servo) se i v dev profilu kompilují s optimalizacemi, takže `--release` není potřeba. První build trvá desítky minut a `target/` zabere řádově 7–20 GB.

## Vývoj

```bash
scripts/dev.sh [--unpinned] [adresa]
```

Skript přeloží prohlížeč, zabalí ho do `target/ServoBrowser.app`, ukončí běžící instanci a spustí novou. Výstup a zprávy z konzole stránek jdou do `target/browser.log`. `--unpinned` spustí prohlížeč s odepnutým bočním panelem.

`dev.sh` aplikaci podepíše první identitou „Apple Development“ (jinou určí `SIGN_IDENTITY`). Se stálým podpisem Klíčenka věří každému novému sestavení a neptá se. Proměnné prostředí předá aplikaci:

- `BROWSER_PASSWORD_STORE=memory`: hesla jen v paměti, bez Klíčenky a bez Touch ID. Slouží k automatickým testům, jen s falešnými přihlášeními.
- `BROWSER_HISTORY=cesta`: jiný soubor historie, aby testy nezapisovaly do skutečné.

Testovací přihlašovací stránka je v `tests/pages`:

```bash
python3 -m http.server -d tests/pages 8765
```

```bash
BROWSER_PASSWORD_STORE=memory BROWSER_HISTORY=/tmp/history.json scripts/dev.sh http://127.0.0.1:8765/login.html
```

Běžící prohlížeč se ovládá přes ladicí socket `target/debug.sock` (zapíná ho proměnná `BROWSER_DEBUG`, kterou nastaví `dev.sh`). Každý příkaz vrací JSON:

```bash
scripts/debug.sh state
```

```bash
scripts/debug.sh pointer 3 400
```

| Příkaz | Akce |
|---|---|
| `state` | stav rozhraní, rozložení (rámečky karty, kapslí, stránky), panely, okno |
| `pointer X Y` | simulovaný pohyb myši (body, počátek vlevo nahoře) |
| `leave [left] [top]` | simulovaný odchod myši z okna přes daný okraj |
| `click X Y` | kliknutí do stránky |
| `toggle`, `focus-address`, `unfocus` | připnutí panelu, adresní řádek |
| `type TEXT`, `key up\|down\|enter\|escape\|backspace` | psaní do adresy a klávesy v ní (odpověď obsahuje návrhy) |
| `open TEXT`, `back`, `forward`, `reload` | navigace |
| `new-tab`, `select N`, `close N` | panely |
| `resize W H` | velikost okna |
| `js SKRIPT` | spuštění JavaScriptu ve stránce |
| `screenshot CESTA` | snímek stránky do PNG |
| `passwords` | uložené účty (bez hesel), weby „nikdy neukládat“, stav nabídky a dotazu |
| `password-add URL JMÉNO HESLO`, `password-import CESTA` | testovací přihlášení, import CSV (jen s úložištěm v paměti) |
| `password-pick N` | výběr účtu N z nabídky pod přihlašovacím polem |
| `password-prompt save\|not-now\|never` | odpověď na dotaz na uložení hesla |
| `help` | seznam příkazů |

Geometrie rozhraní a logika najetí myší jsou v `src/layout.rs` bez závislosti na AppKitu a pokrývají je testy (`cargo test`).

### Sestavení ke stažení

```bash
scripts/package.sh
```

Vytvoří `target/dist/ServoBrowser-VERZE.dmg` s optimalisovaným sestavením. Aplikace běží jen na Macu s Apple Silicon a macOS 26 nebo novějším.

Aplikace běží s hardened runtime. Výjimky pro JIT JavaScriptu jsou v `scripts/entitlements.plist`.

Když je v Klíčence certifikát „Developer ID Application“, skript jím aplikaci i DMG podepíše. Je-li uložený profil `servo-browser` pro `notarytool`, DMG navíc pošle k notarisaci a připojí k němu výsledek (staple). Takové DMG se otevře bez varování. Profil se uloží jednou:

```bash
xcrun notarytool store-credentials servo-browser --apple-id APPLE_ID --team-id TEAM_ID
```

Bez certifikátu je podpis ad hoc a Gatekeeper aplikaci po stažení zablokuje. Tester ji pak při prvním spuštění povolí v Nastavení systému ▸ Soukromí a zabezpečení ▸ Přesto otevřít. Jiný certifikát nebo profil určí `SIGN_IDENTITY` a `NOTARY_PROFILE`.

## Rozhraní

Rozhraní je ve stylu Liquid Glass z macOS 26. Boční panel s panely jde připnout, nebo odepnout (tlačítko ▯ nebo ⇧⌘L):

```text
 připnutý panel                              odepnutý panel
┌─────────────────┬────────────────────┐    ┌──────────────────────────────────────┐
│╭───────────────╮│                    │    │                                      │
││ ● ● ● ▯  ‹ › ↻││                    │    │                                      │
││ ( adresa…    )││  stránka (Servo)   │    │       stránka přes celé okno         │
││ ▣ Stránka 1 × ││                    │    │                                      │
││ + Nový panel  ││                    │    │                                      │
│╰───────────────╯│                    │    │                                      │
└─────────────────┴────────────────────┘    └──────────────────────────────────────┘
```

- **Připnutý panel** je skleněná karta vedle stránky, nic nepřekrývá. Jsou v ní semafory, navigace, adresní řádek a panely s faviconami.
- **Odepnutý panel** uvolní stránce celé okno včetně horního okraje:
  - Najetím myší k levému okraji okna se karta vysune přes stránku, která pod sklem prosvítá. Po odjetí myší zmizí.
  - Najetím myší k hornímu okraji se objeví skleněné kapsle `● ● ● (▯) (‹ › ↻) ( adresa… ) (+)`, také přes stránku. ⌘L je ukáže taky.
  - Dokud se píše do adresního řádku, karta ani kapsle nezmizí.
- **Adresní řádek** je skleněná kapsle. Po kliknutí se vybere celá adresa.
- **Napovídání** z historie: při psaní se adresa doplní přímo v řádku (doména, po napsání `/` celá stránka) a doplněk zůstane vybraný, takže ho další psaní přepíše a Backspace smaže. Pod řádkem se objeví skleněný seznam navštívených stránek s titulkem a adresou. Šipkami se v něm vybírá, Enter nebo kliknutí stránku otevře, Esc seznam zavře a druhý Esc vrátí adresu stránky.
- **Historie** navštívených stránek (adresa, titulek, počet a čas návštěv) je v `~/Library/Application Support/ServoBrowser/history.json`, jiný soubor jde nastavit proměnnou `BROWSER_HISTORY`. Návrhy řadí podle shody s napsaným textem a podle toho, jak často a jak nedávno byla stránka navštívená.

## Hesla

Prohlížeč má vlastního správce hesel v Klíčence macOS. Hesla správce hesel od Applu (Safari, aplikace Hesla) prohlížeče třetích stran nemohou číst, takže se jednou převezmou importem.

- **Vyplnění:** po kliknutí do pole pro jméno nebo heslo se pod ním objeví skleněná nabídka uložených účtů pro tento web. Po výběru účtu a ověření přes Touch ID (nebo heslo k Macu) se jméno a heslo vyplní.
- **Uložení:** po odeslání přihlašovacího formuláře se vpravo nahoře objeví dotaz *Uložit heslo?* s volbami Uložit, Teď ne a Nikdy pro tento web. U uloženého jména s jiným heslem nabídne *Aktualizovat*. Stejné heslo se neptá.
- **Weby:** hesla se sdílejí v rámci registrované domény, tedy `accounts.example.com` i `www.example.com`, ale ne `example.org`. Heslo uložené na https se nikdy nenabídne stránce na http.
- **Import:** Soubor ▸ Importovat hesla… načte CSV z aplikace Hesla (Soubor ▸ Exportovat všechna hesla), funguje i export z Chromu a Firefoxu. Exportovaný soubor obsahuje hesla nešifrovaně, po importu ho smažte.
- **Uložení na disku:** každé heslo je obecná položka v přihlašovací Klíčence se službou `Servo Browser: <origin>`, viditelná v aplikaci Klíčenka. Weby „nikdy neukládat“ jsou v `password-never-save.json` vedle historie.

Stránku sleduje uživatelský skript (`src/autofill.rs`), který běží jen v hlavním rámu. Prohlížeči posílá zprávy přes `console.log` se značkou. Ty se nikdy nevypisují do logu, protože obsahují hesla. Prohlížeč se řídí skutečnou adresou panelu, ne obsahem zprávy. Heslo vyplní jen do hlavního rámu panelu, pro který bylo vybráno, a jen pokud panel pořád zobrazuje web daného účtu.

## Webové funkce

Některá webová API jsou v Servu 0.8 experimentální a ve výchozím stavu vypnutá. Prohlížeč zapíná ta, která běžné weby potřebují:

- `IntersectionObserver` a `ResizeObserver`
- IndexedDB
- Web Animations
- CSS sloupce
- WebGL 1 a 2

Seznam je ve funkci `preferences()` v `src/app.rs`. WebGL navíc vyžaduje cargo funkci `webgl` crate `servo` (viz `Cargo.toml`).

Zprávy z konzole stránek (`console.log`, chyby JavaScriptu) se vypisují do terminálu, kromě zpráv skriptu pro hesla.

## Ovládání

| Zkratka | Akce |
|---|---|
| ⌘L | adresní řádek |
| ↑ / ↓, Enter, Esc | výběr návrhu v adresním řádku, otevření, zavření |
| ⇧⌘L | připnout / odepnout boční panel |
| ⌘T / ⌘W | nový / zavřít panel |
| Ctrl+Tab / Ctrl+Shift+Tab | přepínání panelů |
| ⌘R | obnovit |
| ⌘[ / ⌘] | zpět / vpřed |
| ⌘+ / ⌘− / ⌘0 | zoom |
| ⌘A / ⌘C / ⌘V / ⌘X / ⌘Z | úpravy textu (menu Úpravy) |
| ⌘Q | konec |

Import hesel je v menu Soubor ▸ Importovat hesla….

## Struktura

- `src/main.rs`: start, argumenty příkazové řádky
- `src/app.rs`: panely (`WebView`), delegát Serva, zkratky, předávání vstupu stránce
- `src/chrome.rs`: nativní rozhraní v AppKitu (tlačítka, sklo, animace, seznam panelů)
- `src/layout.rs`: rozložení rozhraní a logika najetí myší, testovatelné bez AppKitu
- `src/history.rs`: historie navštívených stránek a řazení návrhů
- `src/suggestions.rs`: napovídání v adresním řádku (doplnění, seznam, klávesy)
- `src/passwords.rs`: úložiště hesel (Klíčenka, paměť), shoda webů, „nikdy neukládat“, import CSV
- `src/autofill.rs`: skript ve stránce, zprávy z něj, vyplnění, Touch ID
- `src/password_ui.rs`: nabídka účtů pod polem a dotaz na uložení
- `src/app/password_flow.rs`: průběh vyplnění, uložení a importu v prohlížeči
- `src/debug.rs`: ladicí socket
- `src/input.rs`: převod událostí myši a klávesnice z winitu do Serva
- `src/address.rs`: vyhodnocení adresního řádku a stránka nového panelu

Ovládací prvky posílají příkazy (`UiCommand`) přes event loop winitu. Události myši nad stránkou zachytí view winitu, aplikace je přepočítá na souřadnice stránky a předá Servu.

## Kam dál

- Dialogy (`alert`, `confirm`), výběr souborů a kontextové menu: `WebViewDelegate::show_embedder_control`
- Přetahování panelů, připnuté panely, historie a záložky
- Stahování souborů, oprávnění (`request_permission`), ukládání sezení
