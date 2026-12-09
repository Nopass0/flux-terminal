# Сборка и релизы Flux Terminal

Из корня проекта с установленным Dev Manager:

| Команда | Результат |
| --- | --- |
| `dm alias ls` | Таблица команд Flux. Скрипт для Dev Manager 1.0.0. |
| `dm list services` / `dm list profiles` | Сервисы и профили проекта средствами Dev Manager. |
| `dm config validate` | Проверить конфигурацию. |
| `dm build` | Debug-сборка с зафиксированными зависимостями. |
| `dm test desktop` | Нативные тесты. |
| `dm start --profile=desktop` | Открыть приложение без watcher и автоперезапуска. |
| `dm logs desktop` / `dm stop` | Логи и остановка. |
| `dm --env release build` | Нативные тесты, затем release-бинарник под текущую ОС. |

Сборка, тесты и пробный запуск проверены на Linux с CLI `dm 1.0.0` из [официальной сборки Dev Manager](https://github.com/Nopass0/dev_manager/actions/runs/48241849254). Последний опубликованный [релиз самого Dev Manager](https://github.com/Nopass0/dev_manager/releases/latest) — это другой канал поставки; если старая версия не понимает Lua, используйте `dm list services` и `dm list profiles`. Утилита не загружает и не устанавливает себя по команде сборки этого проекта.

## Пакеты GitHub Releases

GitHub Actions на Windows и Ubuntu запускает нативные тесты из `Cargo.lock`, затем проверяет Rustdoc, собирает релиз и создаёт ZIP со своим SHA-256. Windows-проверка запускает нативные ConPTY-тесты: простой кросс-компилятор их не заменяет. PR получает результаты тестов и пакеты как артефакты; релиз из PR не публикуется.

После **обоих** успешных заданий актуальный коммит `main` может создать в GitHub релиз `v<version>` из версии в `Cargo.toml`. Текущие файлы — `flux-terminal-windows-x64.zip` и `flux-terminal-linux-x64.zip` со своими `.sha256`. Действующий релиз не перезаписывается; для следующего релиза повысьте версию в `Cargo.toml` и обновите `Cargo.lock`. Публикация идёт с краткоживущим токеном Actions, а сборка и тесты не имеют прав записи.

На Windows распакуйте ZIP и запустите `flux-terminal.exe`. Сверка:

```powershell
Get-FileHash .\flux-terminal-windows-x64.zip -Algorithm SHA256
```

На Linux после скачивания ZIP и файла с хешем:

```sh
sha256sum -c flux-terminal-linux-x64.zip.sha256
unzip flux-terminal-linux-x64.zip -d flux-terminal
./flux-terminal/flux-terminal
```

Linux-пакет собран на Ubuntu 24.04 и требует совместимую glibc, графический сеанс X11 и Vulkan; это не полностью статическая сборка для любого дистрибутива. Хеш подтверждает целостность скачанного файла, но не заменяет подпись приложения.
