-- Print a local, read-only table of Flux development commands.
-- This script never spawns a process, reads secrets or changes project files.
local commands = {
    {"dm list services", "Что можно запустить"},
    {"dm list profiles", "Профили запуска"},
    {"dm config validate", "Проверить dm.yaml"},
    {"dm build", "Быстрая debug-сборка"},
    {"dm test desktop", "Тесты Rust, PTY и Rustdoc"},
    {"dm start --profile=desktop", "Открыть Flux Terminal"},
    {"dm logs desktop", "Логи запущенного окна"},
    {"dm stop", "Остановить запуск Dev Manager"},
    {"dm --env release build", "Тесты и релизная сборка под текущую ОС"},
}
print("Flux Terminal / команды проекта")
print(string.rep("-", 82))
for _, row in ipairs(commands) do
    print(string.format("%-34s %s", row[1], row[2]))
end
