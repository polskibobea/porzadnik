# Porządnik

Okienkowy program w Rust dla Windows. SQLite zapisuje listę katalogów, reguły oraz indeks plików ze ścieżkami, rozmiarami w bajtach i datami modyfikacji. Baza znajduje się w `%LOCALAPPDATA%\Porzadnik\porzadnik.sqlite3`.

## Użycie

1. Dodaj katalogi przyciskiem **Dodaj katalog…**. Skan obejmuje pliki bezpośrednio w każdym wybranym katalogu. Podkatalog możesz dodać osobno.
2. Ustaw czas przechowywania w dniach, np. 7 dla `.tmp` i 30 dla `.log`. Termin liczy się od ostatniej modyfikacji.
3. Kliknij **Skanuj katalogi**. Program obserwuje aktywność przez Windows ETW. Plik zostaje zapisany najwcześniej po 10 sekundach od ostatniej zaobserwowanej aktywności, z dodatkowym marginesem na dostarczenie zdarzeń. Pliki, które pozostają zajęte, można ponownie sprawdzić w kolejnym skanie.
4. Otwórz **Podgląd sprzątania**, zaznacz pliki i potwierdź przeniesienie do Kosza. Program przed operacją ponownie sprawdza aktualny stan, regułę i aktywność.

Obserwacja ETW wymaga lokalnych ścieżek z literą dysku i uprawnień do śledzenia Windows. Jeśli Windows odmówi dostępu, uruchom program z konta z odpowiednimi uprawnieniami, np. jako administrator. Przy starcie sesji aplikacja sprawdza odbiór zdarzenia odczytu. Przerwanie sesji lub zgłoszona utrata zdarzeń zatrzymuje skan. ETW działa w trakcie skanowania i przenoszenia do Kosza. Odczyty sprzed rozpoczęcia obserwacji, operacje przypisane do innej ścieżki tego samego pliku i jeszcze niedostarczone zdarzenia mogą być niewidoczne.

## Budowanie i testy

```powershell
cargo test --locked
cargo build --release --locked
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target/release/porzadnik.exe dist/porzadnik.exe
```

Test integracyjny ETW uruchom z odpowiednimi uprawnieniami i na lokalnym dysku.

```powershell
cargo test --locked windows_etw_reads_from_another_process -- --ignored --nocapture
```
