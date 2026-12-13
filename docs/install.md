# Установка Зодчего 1.0.12

## macOS

На [странице версии](https://github.com/Inkasor/zodchi/releases/tag/v1.0.12) выберите `zodchi-1.0.12-macos-arm64.pkg` для Apple Silicon или `zodchi-1.0.12-macos-x64.pkg` для Intel. Тип процессора указан в меню Apple → «Об этом Mac». Скачайте также одноимённый файл с окончанием `.sha256`. Из папки загрузки выполните `shasum -a 256 -c zodchi-1.0.12-macos-arm64.pkg.sha256` (на Intel замените arm64 на x64).

Откройте PKG через Finder и пройдите шаги установщика. Пакет не подписан Developer ID и не прошёл нотариализацию Apple. Если macOS блокирует запуск, не отключайте защиту. Программа устанавливается в `/usr/local/lib/zodchi`, команда — в `/usr/local/bin/zodchi`. Нужны права администратора. Проверка после установки — `zodchi --version`, затем `zodchi demo` с Git и Node.js 24 или новее. Из каталога своего проекта выполните `zodchi onboard`.

## Linux x64

Скачайте `zodchi-1.0.12-linux-x64.tar.gz` и соответствующий файл суммы из того же выпуска. Проверьте `sha256sum -c zodchi-1.0.12-linux-x64.tar.gz.sha256`. Распакуйте архив в пустой каталог и выполните из него `./bin/zodchi --version` и `./bin/zodchi demo` (Git и Node.js 24+).

На macOS и Linux для подключения агента можно указать локальный marketplace из каталога `lib/zodchi` внутри установки. Плагин и обновления устанавливаются отдельно. Следующие команды PowerShell относятся к Windows.

## Windows x64

Репозиторий находится по адресу https://github.com/Inkasor/zodchi. Инструкция подходит пользователю и ИИ-агенту. Права администратора не нужны, запускай обычный PowerShell.

## Перед запуском

Если владелец просит установить для текущего клиента, выбери его. Уточни выбор только при неоднозначности.

- `codex` или `claude` проверяет программы и подключает плагин. Нужны установленный клиент и Node.js 24 или новее.
- `cli` только распаковывает и проверяет программы.

## Скачать и прочитать

```powershell
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:TEMP "zodchi-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $dir | Out-Null
$script = Join-Path $dir 'install.ps1'
Invoke-WebRequest -UseBasicParsing -Uri 'https://raw.githubusercontent.com/Inkasor/zodchi/v1.0.12/scripts/install.ps1' -OutFile $script
Get-Content -LiteralPath $script -Raw -Encoding UTF8
```

Прочитай весь файл. Агент объясняет владельцу, что скрипт скачивает архив, записывает файлы в `%LOCALAPPDATA%\Zodchi`, запускает проверки, по умолчанию добавляет проверку обновлений в планировщик Windows и для `codex` или `claude` меняет настройки плагинов. Прямая просьба установить и подключить плагин уже даёт это разрешение.

## Установить

В той же сессии PowerShell выполни строку для выбранного клиента. Для Claude Code замени codex на claude, для одних программ укажи cli.

```powershell
& $script -Client codex
```

## Из скачанных файлов

Скачай в одну папку [ZIP](https://github.com/Inkasor/zodchi/releases/download/v1.0.12/zodchi-1.0.12-windows-x64.zip) и [SHA-256](https://github.com/Inkasor/zodchi/releases/download/v1.0.12/zodchi-1.0.12-windows-x64.zip.sha256), сохранив их имена. Скрипт получи и прочитай, как описано выше. Замени путь и клиент на свои.

```powershell
& $script -Client cli -Archive '.\zodchi-1.0.12-windows-x64.zip'
```

## Проверить

Успешный запуск выводит строку `Verified` с полным путём к `zodchi.exe`. Установщик не меняет `PATH`, для следующих запусков используй стабильную команду `& "$env:LOCALAPPDATA\Zodchi\zodchi.ps1" version`.

Для `codex` или `claude` открой новый чат и попроси вызвать `zodchi-brief` для выбранного проекта. Статус `local adapter unavailable` ожидаем без локального адаптера.

Сразу проверь [одну задачу владельца](try.md), если есть подходящие входные данные. Для разовой сводки без перезапуска клиента используй [инструкцию агента](for-agents.md#необязательный-навык-для-codex-и-claude-code) из каталога установки. Различай проверку комплекта и результат в проекте. Установка не разрешает запуск платных работ или изменение проекта.

## Проверка и установка инструментов

Команды этого раздела требуют обёртку `zodchi.ps1` с поддержкой инструментов. Их наличие в релизе 1.0.12 эта инструкция не подтверждает. Команда `doctor` из установленной обёртки требует Node.js 24, он нужен и для режима `project`.

Примеры выполняют из корня доверенной чистой копии репозитория Зодчего.

```powershell
$zodchi = "$env:LOCALAPPDATA\Zodchi\zodchi.ps1"
& $zodchi doctor core
& $zodchi doctor profile config/engine.json
& $zodchi doctor profile config/project-tools.json
& $zodchi doctor profile config/gateway.json --provider claude
```

`doctor` только проверяет инструменты. `project check` выполняет проверки профиля с правами текущего пользователя, поэтому сначала прочитайте профиль.

```powershell
$env:Z3_TRUSTED_ROOT = (Get-Location).Path
& $zodchi project check config/gateway.json
```

Слоты и состояния описаны [в инструкции по проверке](verify.md#инструменты-и-слоты).

### Инструменты игрового проекта

```powershell
& $zodchi doctor game
```

`doctor game` только читает и проверяет инструменты игрового проекта. Файлы проекта он не меняет и инструменты не устанавливает. Результат не подтверждает работоспособность или качество игры.

[Из какого каталога запускать команду для игрового проекта, здесь пока не описано.]

### Явные пути

`doctor` поддерживает переменные `ZODCHI_CLAUDE_BIN` и `ZODCHI_CODEX_BIN` с путями к `claude` и `codex`. В `ZODCHI_TOOL_ESLINT` задают абсолютный путь к `eslint/bin/eslint.js`, в `ZODCHI_TOOL_BSL_LANGUAGE_SERVER` задают абсолютный путь к нативному исполняемому файлу BSL Language Server. Указывайте только файлы, происхождение которых проверили. Файлы `.cmd` не подходят. JavaScript-инструменты запускаются через Node.js по известному входному файлу пакета npm.

Примеры ниже задают переменные только для текущей сессии PowerShell. Каждую команду с `Read-Host` выполняйте отдельно.

```powershell
$env:ZODCHI_TOOL_ESLINT = Read-Host 'Абсолютный путь к eslint/bin/eslint.js'
```

```powershell
$env:ZODCHI_TOOL_BSL_LANGUAGE_SERVER = Read-Host 'Абсолютный путь к BSL Language Server'
```

```powershell
& $zodchi doctor js
& $zodchi doctor bsl
```

### Установка

Устанавливается только один указанный инструмент из встроенного каталога. Сначала посмотрите план.

```powershell
& $zodchi install-tool rustfmt
```

`planned` означает, что команда показана, но не выполнена, а `ready` означает, что инструмент уже готов. Если вы согласны с командой, повторите запрос с `--yes`.

```powershell
& $zodchi install-tool rustfmt --yes
```

`installed` сообщает о выполненной установке. Для `rustfmt` нужен `rustup`. Инструменты без команды установки в каталоге ставят вручную по подсказке `doctor`. Без вашей команды с `--yes` Зодчий ничего не устанавливает и сам не повышает права. Установленный инструмент не добавляется в профиль автоматически.

В исходной копии те же проверки и установка доступны через `node scripts/tools.mjs`, где вместо `install-tool` используется `install`.

## Повторный запуск и ошибки

Повтори ту же команду. Без `-Archive` файлы релиза скачиваются снова. Существующая установка сверяется с архивом и при различиях не перезаписывается.

- Если релиз или файл недоступен, остановись и сообщи владельцу. Другую версию не подставляй.
- Если политика PowerShell запрещает запуск, не меняй её. Сверь SHA-256 архива командой `Get-FileHash` с опубликованной суммой, распакуй в новый постоянный каталог и используй [ручную настройку](for-agents.md#необязательный-навык-для-codex-и-claude-code). При несовпадении суммы остановись.
- Если `zodchi-local` указывает на другой каталог, скрипт остановится. Решение об изменении принимает владелец.
- При другой ошибке передай владельцу её текст.

## Ограничения

Установщик PowerShell предназначен для Windows x64. SHA-256 проверяет соответствие архива файлу суммы, но не подтверждает авторство. Для project run команда zodchi.ps1 находит установленный шлюз автоматически. Доступ к выбранному провайдеру настраивается отдельно. Перед внедрением выполните [проверку gateway](verify.md#проверка-gateway-перед-внедрением).

## Автоматическое обновление

Обновление включено по умолчанию. Задача планировщика Windows запускается при входе в систему и ежедневно в 12:00. Если на GitHub вышел новый стабильный релиз, `update.ps1` скачивает его, проверяет SHA-256 и работу программ, затем переключает версию CLI и шлюза через `current.json`. Старые версии остаются. Открытые процессы продолжают работу на прежней версии. Новый запуск через zodchi.ps1 выбирает активную версию. Сам навык и сценарий обновления остаются от исходной установки. Для изменений в плагине может понадобиться отдельная установка и новая сессия клиента. Регистрацию плагина в Codex и Claude обновление не меняет.

Параметр `-NoAutoUpdate` пропускает создание задачи при установке. Уже существующую задачу он не отключает. Если установщик предупредил об ошибке планирования, проверьте задачу.

Проверка версии и последнего запуска (`LastTaskResult`, равный `0`, означает успешное завершение)

```powershell
$root = Join-Path $env:LOCALAPPDATA 'Zodchi'
$v = (Get-Content "$root\current.json" -Raw | ConvertFrom-Json).version
& "$root\$v\bin\zodchi.exe" version
& "$root\$v\bin\zodchi-gateway.exe" --version
$id = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
Get-ScheduledTask -TaskName "Zodchi Update $id"
Get-ScheduledTaskInfo -TaskName "Zodchi Update $id"
```

Отключение

```powershell
& "$root\1.0.12\scripts\schedule.ps1" -InstallRoot $root -Disable
```

Включение

```powershell
& "$root\1.0.12\scripts\schedule.ps1" -InstallRoot $root
```

Если выбрана другая папка установки, укажите её в `$root`.
