export const catalog = {
  node: {
    group: 'core',
    exe: 'node',
    args: ['--version'],
    why: 'Запуск инструментов Zodchi',
    install: ['winget', 'install', '--id', 'OpenJS.NodeJS.LTS', '--exact', '--source', 'winget'],
    minMajor: 24
  },
  git: {
    group: 'core',
    exe: 'git',
    args: ['--version'],
    why: 'Работа с репозиторием и изменениями',
    install: ['winget', 'install', '--id', 'Git.Git', '--exact', '--source', 'winget']
  },
  claude: {
    group: 'provider',
    exe: 'claude',
    args: ['--version'],
    why: 'Провайдер Claude для автора изменений',
    hint: 'Установите Claude Code вручную по официальной инструкции и добавьте claude в PATH'
  },
  codex: {
    group: 'provider',
    exe: 'codex',
    args: ['--version'],
    why: 'Провайдер Codex для автора изменений',
    hint: 'Установите Codex CLI вручную по официальной инструкции и добавьте codex в PATH'
  },
  cargo: {
    group: 'rust',
    exe: 'cargo',
    args: ['--version'],
    why: 'Сборка и тесты проектов Rust',
    install: ['winget', 'install', '--id', 'Rustlang.Rustup', '--exact', '--source', 'winget']
  },
  rustc: {
    group: 'rust',
    exe: 'rustc',
    args: ['--version'],
    why: 'Компиляция кода Rust',
    install: ['winget', 'install', '--id', 'Rustlang.Rustup', '--exact', '--source', 'winget']
  },
  rustfmt: {
    group: 'rust',
    exe: 'rustfmt',
    args: ['--version'],
    why: 'Форматирование кода Rust',
    install: ['rustup', 'component', 'add', 'rustfmt']
  },
  clippy: {
    group: 'rust',
    exe: 'cargo',
    args: ['clippy', '--version'],
    why: 'Статический анализ кода Rust',
    install: ['rustup', 'component', 'add', 'clippy']
  },
  'rust-analyzer': {
    group: 'rust',
    exe: 'rust-analyzer',
    args: ['--version'],
    why: 'Навигация по коду Rust через LSP',
    install: ['rustup', 'component', 'add', 'rust-analyzer']
  },
  'cargo-deny': {
    group: 'rust',
    exe: 'cargo-deny',
    args: ['--version'],
    why: 'Проверка зависимостей и лицензий Rust',
    install: ['cargo', 'install', 'cargo-deny', '--locked']
  },
  'cargo-machete': {
    group: 'rust',
    exe: 'cargo-machete',
    args: ['--version'],
    why: 'Поиск неиспользуемых зависимостей Rust',
    install: ['cargo', 'install', 'cargo-machete', '--locked']
  },
  'cargo-dylint': {
    group: 'rust',
    exe: 'cargo-dylint',
    args: ['dylint', '--version'],
    why: 'Запуск дополнительных правил анализа Rust',
    install: ['cargo', 'install', 'cargo-dylint', '--locked']
  },
  'dylint-link': {
    group: 'rust',
    exe: 'dylint-link',
    args: null,
    why: 'Компоновка библиотек правил Dylint',
    install: ['cargo', 'install', 'dylint-link', '--locked']
  },
  'cargo-nextest': {
    group: 'rust',
    exe: 'cargo-nextest',
    args: ['nextest', '--version'],
    why: 'Запуск тестов Rust',
    install: ['cargo', 'install', 'cargo-nextest', '--locked']
  },
  'bsl-analyzer': {
    group: 'bsl',
    exe: 'bsl-analyzer',
    args: null,
    why: 'Анализ кода BSL',
    hint: 'Установите bsl-analyzer вручную из доверенного источника и добавьте его в PATH'
  },
  'bsl-language-server': {
    group: 'bsl',
    exe: 'bsl-language-server',
    args: null,
    why: 'Анализ и навигация по коду BSL',
    hint: 'Установите BSL Language Server вручную из доверенного источника и добавьте его в PATH'
  },
  dotnet: {
    group: 'dotnet',
    exe: 'dotnet',
    args: ['--version'],
    why: 'Сборка и тесты проектов .NET',
    hint: 'Установите .NET SDK вручную по официальной инструкции Microsoft'
  },
  'csharp-ls': {
    group: 'dotnet',
    exe: 'csharp-ls',
    args: ['--version'],
    why: 'Навигация по коду C# через LSP',
    install: ['dotnet', 'tool', 'install', '--global', 'csharp-ls']
  },
  csharpier: {
    group: 'dotnet',
    exe: 'csharpier',
    args: ['--version'],
    why: 'Форматирование кода C#',
    install: ['dotnet', 'tool', 'install', '--global', 'csharpier']
  },
  tsc: {
    group: 'js',
    exe: 'tsc',
    args: null,
    why: 'Проверка типов TypeScript',
    hint: 'Установите TypeScript вручную через доверенный менеджер пакетов'
  },
  biome: {
    group: 'js',
    exe: 'biome',
    args: null,
    why: 'Форматирование и анализ кода JavaScript и TypeScript',
    hint: 'Установите Biome вручную через доверенный менеджер пакетов'
  },
  prettier: {
    group: 'js',
    exe: 'prettier',
    args: null,
    why: 'Форматирование кода',
    hint: 'Установите Prettier вручную через доверенный менеджер пакетов'
  },
  oxlint: {
    group: 'js',
    exe: 'oxlint',
    args: null,
    why: 'Линтинг кода JavaScript и TypeScript',
    hint: 'Установите Oxlint вручную через доверенный менеджер пакетов'
  },
  eslint: {
    group: 'js',
    exe: 'eslint',
    args: null,
    why: 'Линтинг кода JavaScript и TypeScript',
    hint: 'Установите ESLint вручную через доверенный менеджер пакетов'
  },
  knip: {
    group: 'js',
    exe: 'knip',
    args: null,
    why: 'Поиск неиспользуемых файлов, экспортов и зависимостей',
    hint: 'Установите Knip вручную через доверенный менеджер пакетов'
  },
  depcruise: {
    group: 'js',
    exe: 'depcruise',
    args: null,
    why: 'Проверка связей между модулями',
    hint: 'Установите dependency-cruiser вручную через доверенный менеджер пакетов'
  }
}
