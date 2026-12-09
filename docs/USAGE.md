# Работа с Flux Terminal

## Первый запуск

1. Установите Rust и MSVC Build Tools по [инструкции в README](../README.md#запуск-из-исходников-на-windows).
2. Запустите Flux из корня репозитория. Дождитесь приглашения оболочки в окне приложения.
3. Напечатайте `Write-Output "Hello from Flux"` и нажмите Enter. Новая строка вывода должна появиться внутри Flux.
4. Проверьте интерактивный ввод: выполните `Read-Host "Your name"`, введите ответ и нажмите Enter.
5. Для прерывания открытой команды используйте Ctrl+C. Например, запустите `Start-Sleep -Seconds 20`, прервите её и убедитесь, что снова появилось приглашение.

Команды PowerShell действуют на текущую систему. Если перед вами каталог реального проекта, пробуйте запуск и горячие клавиши на безопасных командах из этого примера.

## Горячие клавиши

| Клавиши | Действие |
| --- | --- |
| Ctrl+Shift+T / Ctrl+Shift+W | Новая вкладка / закрыть текущую |
| Ctrl+Tab | Следующая вкладка |
| Ctrl+Shift+F | Найти в видимом выводе, Esc закрывает поиск |
| Ctrl+Shift+C / Ctrl+Shift+V | Копировать видимый вывод / вставить текст |
| Shift+Page Up / Shift+Page Down | Прокрутить историю |
| Ctrl+Shift+P | Открыть оформление |
| Ctrl+C / Tab | Прервать команду / дополнение в оболочке |

## Своя тема

Ищите или создайте `theme.toml` по одному из адресов:

| Платформа | Путь по умолчанию |
| --- | --- |
| Windows | `%APPDATA%\FluxTerminal\theme.toml` |
| Linux | `${XDG_CONFIG_HOME:-$HOME/.config}/flux-terminal/theme.toml` |

В PowerShell создайте каталог и откройте файл:

```powershell
$themeDir = Join-Path $env:APPDATA 'FluxTerminal'
New-Item -ItemType Directory -Force $themeDir | Out-Null
notepad (Join-Path $themeDir 'theme.toml')
```

Например, спокойная тёмная палитра с фиолетовым акцентом и выключенными переходами:

```toml
[theme]
preset = "violet"
accent = "#B49BFF"
background = "#0F1420"
panel = "#191D30"
foreground = "#EBE5FA"
muted = "#A1AAC0"
motion = false
font_size = 13.0
```

Палитры `carbon`, `violet` и `glacier` задают основу; перечисляйте только те цвета, которые хотите переопределить. Цвета задаются в формате `#RRGGBB`, размер шрифта — от 10 до 22 логических пикселей. Файл должен быть UTF-8 и занимать не более 16 КиБ. Неизвестное поле или неверное значение отклоняет файл целиком. После правки выберите **Appearance → Reload theme.toml** или перезапустите Flux. Чтобы попробовать другую тему без замены основной, укажите полный путь к файлу в переменной `FLUX_TERMINAL_CONFIG` перед запуском:

```powershell
$env:FLUX_TERMINAL_CONFIG = (Join-Path $PWD 'my-theme.toml')
cargo run --locked --release --target x86_64-pc-windows-msvc
```

На Linux для проверки можно использовать встроенную оболочку системы: Flux берёт путь из `$SHELL` или использует `/bin/sh`, если переменная не задана. Вместо примера PowerShell выполните `printf '%s\n' 'Hello from Flux'`.

## Если что-то не работает

| Признак | Что проверить |
| --- | --- |
| `cargo` или `rustup` не распознаётся | Переоткройте PowerShell после установки Rust, затем проверьте `cargo --version` и `rustup show`. |
| Сборщик не нашёл `link.exe` | В Visual Studio Installer проверьте MSVC и Windows SDK; повторите запуск из Developer PowerShell. |
| PowerShell не найден | Проверьте `Get-Command powershell.exe`. Команда `pwsh` относится к PowerShell 7 и не служит заменой имени `powershell.exe` в конфигурациях, где требуется конкретный файл. |
| Графическое окно не появилось | Запускайте программу в обычном сеансе рабочего стола. Приложите первую ошибку из консоли, результат `rustc -Vv` и версию Windows. |
| Некорректно отображается конкретная программа | Укажите оболочку, команду, ожидаемый вывод и что появилось на экране. По возможности повторите на синтетическом примере без токенов и личных данных. |
