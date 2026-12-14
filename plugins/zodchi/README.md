# Зодчий

Навык `zodchi-brief` для Codex и Claude Code. Если CLI установлен, а проект доверенный, главный шаг — один вызов `project guide` из корня проекта. В Windows это `zodchi.ps1 project guide [PROFILE]` (стабильный путь `%LOCALAPPDATA%/Zodchi/zodchi.ps1`), в macOS и Linux `zodchi project guide [PROFILE]`. Программа читает предыдущий пакет и роли и предлагает следующий шаг. Локальный адаптер для `project guide` не требуется.

`scripts/brief.mjs` даёт необязательный обзор файлов. Запустите его через Node.js с абсолютным путём к корню проекта. Журнал и очередь видны в нём только с настроенным локальным адаптером `~/.zodchi/brief/local.mjs`, без него видны только признаки проекта.

Сам по себе плагин не устанавливает CLI Зодчего. Для Windows x64 запустите `scripts/install.ps1 -Client codex` или `scripts/install.ps1 -Client claude` из нового установщика ZIP. Он установит CLI и подключит плагин из marketplace `zodchi-local`. Если инструменты выбранного клиента активны, при следующих обновлениях для него будет обновляться и навык. После установки откройте новый чат. При подключении плагина установщику нужен Node.js 24 или новее. Установкам 1.0.14 нужен один запуск нового установщика.

В macOS и Linux после обновления пакета синхронизируйте включённый локальный навык командой `zodchi project skills sync codex` или `zodchi project skills sync claude`.

Отдельный `onboard` верхнего уровня (не `project onboard`) нужен только для подробностей или в версиях до 1.0.15. В комплекте 1.0.15 это `skills/zodchi-brief/scripts/onboard/tool-onboard.mjs`. Запускайте его через Node.js 24 из корня доверенного проекта. Нужен Git. Файлы проекта остаются без изменений. В исходной копии используйте `scripts/tools.mjs onboard`.
