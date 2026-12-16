# Porządnik

Okienkowy program w Rust dla Windows. SQLite zapisuje listę katalogów, reguły przechowywania i kategoryzowania oraz indeks plików ze ścieżkami, rozmiarami w bajtach i datami modyfikacji. Baza znajduje się w `%LOCALAPPDATA%\Porzadnik\porzadnik.sqlite3`.

## Użycie

Interfejs automatycznie dopasowuje jasny lub ciemny motyw do ustawienia aplikacji w Windows, także po zmianie ustawienia przy otwartym Porządniku.

1. Dodaj katalogi przyciskiem **Dodaj katalog…**. Skan obejmuje pliki bezpośrednio w każdym wybranym katalogu. Podkatalog możesz dodać osobno.
2. W widoku **Reguły** ustaw czas przechowywania w dniach, np. 7 dla `.tmp` i 30 dla `.log`. Termin liczy się od ostatniej modyfikacji.
3. Kliknij **Skanuj katalogi**. Program obserwuje aktywność przez Windows ETW. Plik zostaje zapisany najwcześniej po 10 sekundach od ostatniej zaobserwowanej aktywności, z dodatkowym marginesem na dostarczenie zdarzeń. Pliki, które pozostają zajęte, można ponownie sprawdzić w kolejnym skanie.
4. Otwórz widok **Sprzątanie**, zaznacz pliki i potwierdź przeniesienie do Kosza. Zaznaczenie pozostaje aktywne po zmianie strony, a podgląd pokazuje łączny rozmiar wybranych plików. Program przed operacją ponownie sprawdza aktualny stan, regułę i aktywność.

Kliknij **Odśwież podgląd**, aby uwzględnić pliki, które od otwarcia listy osiągnęły wiek wymagany przez regułę. Wszystkie strony podglądu używają tego samego czasu odniesienia. Odświeżenie czyści bieżące zaznaczenie.

Przed przekazaniem pliku do Kosza Porządnik przenosi go przez otwarty uchwyt do podkatalogu `.porzadnik-…` w katalogu źródłowym. Oryginalna nazwa pliku jest zachowana. Po przywróceniu z Kosza przenieś plik z tego podkatalogu o jeden poziom wyżej. Jeśli Windows podczas przywracania zgłosi brak podkatalogu, utwórz go według ścieżki pokazanej we właściwościach pliku w Koszu. Po przerwaniu działania programu plik może pozostać w tym podkatalogu. W razie błędu przenoszenia program próbuje przywrócić plik na pierwotną ścieżkę bez nadpisywania pliku, który już się tam znajduje.

Po aktualizacji uruchom skan przed sprzątaniem. Wpisy ze starszej wersji pozostają w bazie, a w podglądzie pojawią się po potwierdzeniu identyfikatora pliku w nowym skanie. Gdy skan zostanie anulowany lub sesja ETW zgłosi problem przed zapisaniem wyników, baza zachowuje poprzedni indeks. Raport skanu pokazuje przykładowe powody pominięcia plików.

Jeśli podczas skanowania katalog stanie się niedostępny, jego pliki znikną z podglądu sprzątania do czasu ponownej weryfikacji. Wyniki skanowania pozostałych katalogów zostaną zapisane.

Obserwacja ETW wymaga lokalnych ścieżek z literą dysku i uprawnień do śledzenia Windows. Jeśli Windows odmówi dostępu, uruchom program z konta z odpowiednimi uprawnieniami, np. jako administrator. Przy starcie sesji aplikacja sprawdza odbiór zdarzenia odczytu. Przerwanie sesji lub zgłoszona utrata zdarzeń zatrzymuje skan. ETW działa w trakcie skanowania i przenoszenia do Kosza. Odczyty sprzed rozpoczęcia obserwacji, operacje przypisane do innej ścieżki tego samego pliku i jeszcze niedostarczone zdarzenia mogą być niewidoczne.

## Kategoryzowanie plików

1. Dodaj folder źródłowy w widoku **Katalogi**.
2. Wybierz **Reguły → Kategoryzowanie** i zapisz folder źródłowy, rozszerzenie i folder docelowy. Na przykład wybierz `Pobrane`, wpisz `.pdf` i wskaż istniejący folder `Dokumenty\PDF` na tym samym woluminie.
3. Kliknij **Skanuj katalogi**, a następnie otwórz widok **Kategoryzowanie**. Podgląd obejmuje pliki leżące bezpośrednio w folderze źródłowym i pokazuje pełną ścieżkę docelową każdego pliku.
4. Zaznacz pliki i potwierdź **Przenieś pliki**. Program ponownie sprawdza ich aktywność przez ETW, zachowuje nazwy i pomija zajęte pliki oraz kolizje nazw. Powody pominięcia znajdziesz w **Szczegóły** na pasku stanu.

## Budowanie i testy

```powershell
cargo test --locked
cargo build --release --locked
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target/release/porzadnik.exe dist/porzadnik.exe
```

Testy integracyjne uruchom z uprawnieniami do obserwacji ETW i na lokalnym dysku z działającym Koszem. Test sprzątania przenosi do Kosza plik tymczasowy i sprawdza jego odzyskanie.

```powershell
cargo test --locked -- --ignored --nocapture --test-threads=1
```
