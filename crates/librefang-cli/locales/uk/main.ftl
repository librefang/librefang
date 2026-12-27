# --- Daemon lifecycle ---
daemon-starting = Запуск демона...
daemon-stopped = Демон LibreFang зупинений.
kernel-booted = Ядро завантажено ({ $provider }/{ $model })
models-available = Доступно моделей: { $count }
agents-loaded = Завантажено агентів: { $count }
daemon-started-bg = Демон запущений у фоновому режимі
daemon-still-starting = Демон запущений у фоновому режимі та все ще запускається
daemon-stopped-ok = Демон зупинений
daemon-stopped-forced = Демон зупинений (примусово)
daemon-stop-waiting = Очікування завершення роботи демона (PID { $pid })...
daemon-stop-kill-failed = Демон (PID { $pid }) усе ще працює після примусового завершення
daemon-stop-kill-failed-fix = Завершіть процес { $pid } вручну, а потім запустіть команду знову
daemon-stop-timeout = Демон не зупинився протягом { $secs } с
daemon-error = Помилка демона: { $error }
daemon-already-running = Демон уже запущений на { $url }
daemon-already-running-fix = Використовуйте `librefang status` для перевірки або спочатку зупиніть його
daemon-not-running-start = Демон не запущений. Запустіть його за допомогою: librefang start
daemon-no-running-found = Запущеного демона не знайдено
daemon-no-running-found-fix = Чи запущений він? Перевірте за допомогою: librefang status
daemon-restarting = Перезапуск демона...
daemon-no-running-starting = Запущеного демона не знайдено; запуск нового демона
daemon-bg-exited = Фоновий демон завершив роботу до того, як став працездатним ({ $status })
daemon-bg-exited-fix = Перевірте логи запуску: { $path }
daemon-bg-wait-fail = Помилка під час очікування фонового демона
daemon-bg-wait-fail-fix = { $error }. Перевірте логи запуску: { $path }
daemon-launch-fail = Не вдалося запустити фоновий демон
daemon-no-running-auto = Демон не запущений — запускаємо зараз...
daemon-started = Демон запущений
daemon-start-fail = Не вдалося запустити демона: { $error }
daemon-start-fail-fix = Запустіть його вручну: librefang start
shutdown-request-fail = Помилка запиту на вимкнення ({ $status })
could-not-reach-daemon = Не вдалося зв'язатися з демоном: { $error }
# Issue #4693 — after `curl install.sh | sh` upgrades the binary without
# restarting the running daemon, `librefang restart` (new CLI) hits the old
# daemon's `/api/shutdown` and is rejected with 401 because the new CLI's
# Authorization header does not match the old daemon's expected key (typical
# trigger: locked vault, rotated `[api] api_key`, or freshly enabled
# dashboard credentials). Surface the cause + auto-fall-back to PID-based
# shutdown so users can move forward without hand-editing config.
shutdown-401-detected = Запит на вимкнення відхилено запущеним демоном (401 Unauthorized).
shutdown-401-explainer = Новий CLI не може автентифікуватися в запущеному демоні. Зазвичай це відбувається після оновлення бінарного файлу за допомогою `curl install.sh | sh` без перезапуску демона — запущений демон було запущено з іншим api_key або не вдалося розблокувати сховище (vault), яке його містить.
shutdown-401-fallback-attempt = Перехід до зупинки на основі PID (PID { $pid })...
shutdown-401-fallback-success = Демон зупинено через PID { $pid }
shutdown-401-fallback-fail = Зупинка на основі PID також не спрацювала.
shutdown-401-fallback-fix = Зупиніть демон вручну, а потім запустіть його знову:
    kill { $pid }    # або: kill -9 { $pid } якщо він не виходить
    librefang start
shutdown-401-no-pid-fix = Не вдалося прочитати PID демона з { $path }. Виконайте `ps -ef | grep librefang`, щоб знайти його, а потім `kill <pid>` та `librefang start`.

# --- Labels ---
label-api = API
label-dashboard = Панель приладів
label-provider = Провайдер
label-model = Модель
label-pid = PID
label-log = Журнал
label-status = Статус
label-agents = Агенти
label-data-dir = Директорія даних
label-uptime = Час роботи
label-version = Версія
label-daemon = Демон
label-id = ID
label-active-agents = Активні агенти
label-pairing-code = Код пейрингу
label-expires = Закінчується
label-yes = так
label-no = ні
label-not-loaded = не завантажено
label-current = Поточна
label-channel = Канал
label-binary = Бінарний файл
label-latest = Остання
label-target = Цільова
label-installed = Встановлено
label-chat-with = Чат із
label-no-response = [немає відповіді]

# --- Hints ---
hint-open-dashboard = Відкрийте панель приладів у браузері або виконайте `librefang chat`
hint-stop-daemon = Використовуйте `librefang stop`, щоб зупинити демона
hint-tail-stop = Ctrl+C зупиняє відстеження логів; демон продовжує працювати
hint-check-status = Виконайте `librefang status`, щоб перевірити готовність
hint-start-daemon = Запустіть його за допомогою: librefang start
hint-start-daemon-cmd = Запуск демона: librefang start
hint-or-chat = Або спробуйте `librefang chat`, що працює без демона
hint-non-interactive = Виявлено неінтерактивний термінал — запуск у швидкому режимі
hint-non-interactive-wizard = Для інтерактивного майстра виконайте: librefang init (у терміналі)
hint-starting-chat = Запуск сесії чату...
hint-no-api-keys = Не знайдено API ключів провайдерів LLM
hint-groq-free = Groq пропонує безкоштовний тариф: https://console.groq.com
hint-ollama-local = Або встановіть Ollama для локальних моделей: https://ollama.com
hint-gemini-free = Gemini пропонує безкоштовний тариф: https://aistudio.google.com
hint-deepseek-free = DeepSeek пропонує 5 млн безкоштовних токенів: https://platform.deepseek.com
guide-title = Швидке налаштування
guide-free-providers-title = Виберіть безкоштовного провайдера для початку (налаштування 2 хв):
guide-get-free-key = Отримайте безкоштовний API ключ
guide-paste-key-placeholder = вставте ваш API ключ сюди
guide-setting-up = Налаштування
guide-testing-key = Тестування ключа...
guide-key-verified = ✓ Ключ підтверджено!
guide-test-key-unverified = ⚠ Не вдалося підтвердити (може все одно працювати)
guide-help-select = ↑↓ навігація  Enter вибір  s/Esc пропустити
guide-help-paste = Вставити ключ + Enter  Esc назад
guide-help-wait = Будь ласка, зачекайте...
guide-paste-key-hint = Скопіюйте API ключ із браузера та вставте його нижче.
hint-could-not-open-browser-visit = Не вдалося відкрити браузер. Відвідайте: { $url }
hint-chat-with-agent = Чат: librefang chat { $name }
hint-agent-lost-on-exit = Примітка: Агент буде втрачений після завершення цього процесу
hint-persistent-agents = Для постійних агентів спочатку запустіть `librefang start`
hint-url-copied = URL скопійовано в буфер обміну
hint-doctor-repair = Виконайте `librefang doctor --repair` для автоматичного виправлення
hint-run-start = Виконайте `librefang start` для запуску демона
hint-config-edit = Виправте за допомогою: librefang config edit
hint-set-key = Або виконайте: librefang config set-key groq

# --- Init ---
init-quick-success = LibreFang ініціалізовано (швидкий режим)
init-interactive-success = LibreFang ініціалізовано!
init-cancelled = Налаштування скасовано.
init-next-start = Запуск демона:  librefang start
init-next-chat = Чат:              librefang chat

# --- Error messages ---
error-home-dir = Не вдалося визначити домашню директорію
error-create-dir = Не вдалося створити { $path }
error-create-dir-fix = Перевірте права доступу для { $path }
error-write-config = Не вдалося записати конфігурацію
error-config-created = Створено: { $path }
error-config-exists = Конфігурація вже існує: { $path }

# --- Daemon communication errors ---
error-daemon-returned = Демон повернув помилку ({ $status })
error-daemon-returned-fix = Перевірте логи демона за допомогою: librefang logs --follow
error-request-timeout = Час очікування запиту минув
error-request-timeout-fix = Агент може обробляти складний запит. Спробуйте ще раз або перевірте `librefang status`
error-connect-refused = Не вдалося підключитися до демона
error-connect-refused-fix = Чи запущений демон? Запустіть його за допомогою: librefang start
error-daemon-comm = Помилка зв'язку з демоном: { $error }
error-daemon-comm-fix = Перевірте `librefang status` або перезапустіть: librefang start

# --- Boot errors ---
error-boot-config = Не вдалося розібрати конфігурацію
error-boot-config-fix = Перевірте синтаксис вашого config.toml: librefang config show
error-boot-db = Помилка бази даних (файл може бути заблокований)
error-boot-db-fix = Перевірте, чи запущений інший процес LibreFang: librefang status
error-boot-auth = Помилка автентифікації провайдера LLM
error-boot-auth-fix = Виконайте `librefang doctor`, щоб перевірити конфігурацію API-ключів
error-boot-generic = Не вдалося завантажити ядро: { $error }
error-boot-generic-fix = Виконайте `librefang doctor`, щоб діагностувати проблему

# --- Require daemon ---
error-require-daemon = `librefang { $command }` вимагає запущеного демона
error-require-daemon-fix = Запустіть демона: librefang start

# --- Provider detection ---
detected-provider = Виявлено { $display } ({ $env_var })
detected-ollama = Виявлено Ollama, що працює локально (API-ключ не потрібен)

# --- Desktop app ---

# --- Dashboard ---
dashboard-opening = Відкриття панелі приладів на { $url }

# --- Agent commands ---
agent-spawned = Агент '{ $name }' запущений
agent-spawned-inprocess = Агент '{ $name }' запущений (у процесі)
agent-spawn-failed = Не вдалося запустити: { $error }
agent-spawn-agent-failed = Не вдалося запустити агента: { $error }
agent-killed = Агент { $id } зупинений.
agent-kill-failed = Не вдалося зупинити агента: { $error }
agent-invalid-id = Некоректний ID агента: { $id }
agent-no-agents = Немає запущених агентів.
agent-spawn-success = Агента успішно запущено!
agent-spawn-inprocess-mode = Агента запущено (внутрішньопроцесний режим).
agent-note-lost = Примітка: Агент буде втрачений після завершення цього процесу.
agent-note-persistent = Для постійних агентів спочатку запустіть `librefang start`.
section-agent-templates = Доступні темплейти агентів

# --- Manifest errors ---
manifest-not-found = Файл маніфесту не знайдено: { $path }
manifest-not-found-fix = Використовуйте `librefang agent new`, щоб запустити з темплейту
error-reading-manifest = Помилка читання маніфесту: { $error }

# --- Status ---
section-daemon-status = Статус демона LibreFang
section-status-inprocess = Статус LibreFang (внутрішньопроцесний)
section-active-agents = Активні агенти
section-persisted-agents = Збережені агенти
label-daemon-not-running = НЕ ЗАПУЩЕНИЙ
label-home = Домашня директорія
label-platform = Платформа
label-sessions = Сесії
label-memory = Пам'ять
label-running = запущено
label-response = Відповідь
label-checks = Перевірки
section-status-locked = Обмежено (потрібен API-ключ)
hint-status-locked = Встановіть `api_key` у ~/.librefang/config.toml, щоб бачити агентів / сесії / пам'ять.
warn-public-bind = публічно прив'язано
warn-key-missing = не встановлено
section-recent-errors = Останні помилки (daemon.log)
section-verbose = Деталі
label-auth = Автентифікація
label-mcp = MCP-сервери
label-peers = OFP-піри
label-channels = Канали
label-skills = Скіли
label-hands = Hands
label-config-warnings = Попередження конфігурації
auth-none = немає (анонімно)
auth-api-key = API-ключ
auth-dashboard-login = логін панелі приладів

# --- Doctor ---
doctor-title = Діагностика LibreFang
doctor-all-passed = Усі перевірки пройдено! LibreFang готовий до роботи.
doctor-repairs-applied = Виправлення застосовано. Запустіть `librefang doctor` знову для перевірки.
doctor-some-failed = Деякі перевірки не пройдено.
doctor-no-api-keys = Не знайдено API-ключів провайдерів LLM!
section-getting-api-key = Отримання API-ключа (безкоштовні тарифи)

# --- Security ---
section-security-status = Стан безпеки
label-audit-trail = Аудиторський слід
label-taint-tracking = Відстеження міток
label-wasm-sandbox = WASM-пісочниця
label-wire-protocol = Мережевий протокол
label-api-keys = API-ключі
label-manifests = Маніфести
value-audit-trail = Ланцюжок хешів Merkle (SHA-256)
value-taint-tracking = Мітки потоку інформації
value-wasm-sandbox = Подвійний облік (паливо + епоха)
value-wire-protocol = Взаємна автентифікація OFP HMAC-SHA256
value-api-keys = Zeroizing<String> (автоочищення при видаленні)
value-manifests = Підписано Ed25519
audit-verified = Цілісність аудиторського сліду підтверджено (ланцюжок Merkle валідний).
audit-failed = Перевірка цілісності аудиторського сліду НЕ ВДАЛАСЯ.

# --- Health ---
health-ok = Демон здоровий
health-degraded = Демон доступний, але повідомляє про несправну підсистему
health-not-running = Демон не запущений.

# --- Channel setup ---
channel-none-configured = Не налаштовано жодного каналу.
channel-use-setup-hint = Використовуйте `librefang channel setup`, щоб додати канал.
channel-reloaded = Канали перезавантажено (запущено { $started } sidecar-процесів).
channel-registry-empty = Реєстр каналів демона порожній.
channel-install-sdk-hint = Встановіть sidecar SDK, щоб адаптери з'явилися в каталозі:
channel-install-sdk-cmd =   pip install librefang-sdk
channel-rerun-setup-hint = Потім повторно виконайте `librefang channel setup`.
channel-all-configured = Усі доступні канали вже налаштовані.
channel-see-list-hint = Використовуйте `librefang channel list`, щоб переглянути їх, або
channel-remove-entry-hint = `librefang channel rm <name>`, щоб спочатку видалити запис.
channel-pick-setup = Оберіть канал для налаштування:
channel-choice-prompt = Вибір [1]: 
channel-unknown-error = Невідомий канал: { $name }
channel-unknown-error-fix = Виконайте `librefang channel list`, щоб переглянути доступні адаптери.
channel-no-configurable-fields = `{ $name }` не має полів для налаштування — немає чого запитувати.
channel-hot-reload-manual-hint = (Ви все одно можете виконати гаряче перезавантаження за допомогою `librefang channel reload`, якщо ви вже відредагували config.toml вручну.)
channel-prompt-secret-keep =   { $label } ({ $key }) [встановлено — залиште порожнім, щоб зберегти]: 
channel-prompt-secret-retype =   { $label } ({ $key }) [встановлено, обовʼязкове — введіть заново, щоб зберегти]:
channel-prompt-default =   { $label } ({ $key }) [{ $current }]: 
channel-prompt-required =   { $label } ({ $key }) *: 
channel-prompt-optional =   { $label } ({ $key }): 
channel-save-rejected = Збереження для `{ $name }` відхилено: { $error }
channel-save-rejected-fix = Запустіть повторно з виправленими значеннями або перевірте лог демона для отримання деталей.
channel-saved-restart-required = ✓ Збережено `{ $name }` — перезапустіть демона, щоб зміни набрали чинності.
channel-saved-hot-reload = ✓ Збережено `{ $name }` — гаряче перезавантаження застосовано.
channel-env-shadowing-warn = Попередження: змінні оточення оболонки затіняють ці токени — видаліть їх та перезапустіть, щоб нове значення набрало чинності: { $keys }
channel-config-read-fail = Не вдалося прочитати { $path }: { $error }
channel-config-read-fail-fix = Виконайте `librefang init`, щоб створити файл конфігурації.
channel-config-parse-fail = Не вдалося розібрати { $path }: { $error }
channel-config-parse-fail-fix = Виправте синтаксис TOML та спробуйте ще раз.
channel-no-entries-to-remove = У config.toml немає записів [[sidecar_channels]] — немає чого видаляти.
channel-no-entry-with-name = Немає запису [[sidecar_channels]] з name="{ $name }".
channel-config-write-fail = Не вдалося записати { $path }: { $error }
channel-config-write-fail-fix = Перевірте права доступу до файлової системи.
channel-removed-entries = ✓ Видалено { $count } запис(ів) [[sidecar_channels]] з назвою `{ $name }`.
channel-hot-reloaded-daemon =   Гаряче перезавантаження демона виконано.
channel-reload-status-warn =   Перезавантаження повернуло { $status }: зміни будуть застосовані при наступному перезапуску демона.
channel-reload-contact-fail-warn =   Не вдалося зв'язатися з демоном для перезавантаження ({ $error }); зміни будуть застосовані при наступному запуску.
channel-reload-daemon-offline =   Демон не запущений; зміни будуть застосовані при наступному запуску.
# --- Vault ---
vault-initialized = Зашифроване сховище ініціалізовано.
vault-not-initialized = Сховище не ініціалізовано.
vault-not-init-run = Сховище не ініціалізовано. Виконайте: librefang vault init
vault-unlock-failed = Не вдалося розблокувати сховище: { $error }
vault-empty-value = Порожнє значення — не збережено.
vault-stored = Збережено '{ $key }' у сховіщі.
vault-store-failed = Не вдалося зберегти: { $error }
vault-removed = Видалено '{ $key }' зі сховища.
vault-key-not-found = Ключ '{ $key }' не знайдено в сховищі.
vault-remove-failed = Не вдалося видалити: { $error }
vault-rotate-no-vault = Файл сховища не знайдено. Спочатку виконайте `librefang vault init`.
vault-rotate-old-key-missing = LIBREFANG_VAULT_KEY_OLD не встановлено. Надайте поточний майстер-ключ (base64 від 32 байтів) перед ротацією.
vault-rotate-new-key-missing = LIBREFANG_VAULT_KEY_NEW не встановлено. Надайте новий майстер-ключ (base64 від 32 байтів) або передайте --from-stdin, щоб зчитати його з stdin.
vault-rotate-stdin-read-failed = Не вдалося зчитати новий ключ із stdin: { $error }
vault-rotate-stdin-empty = Новий ключ, зчитаний із stdin, виявився порожнім.
vault-rotate-same-key = LIBREFANG_VAULT_KEY_OLD та новий ключ ідентичні — відмова від ротації на той самий ключ.
vault-rotate-old-key-invalid = LIBREFANG_VAULT_KEY_OLD не є валідним 32-байтовим ключем base64: { $error }
vault-rotate-new-key-invalid = Новий ключ не є валідним 32-байтовим ключем base64: { $error }
vault-rotate-unlock-failed = Не вдалося розблокувати сховище за допомогою СТАРОГО ключа: { $error }. Перевірте, чи відповідає LIBREFANG_VAULT_KEY_OLD ключу, яким сховище було спочатку зашифровано.
vault-rotate-sentinel-failed = Перевірка сентингеля сховища не вдалася під СТАРИМ ключем: { $error }
vault-rotate-rewrap-failed = Не вдалося перешифрувати сховище новим ключем: { $error }. Оригінальний файл сховища не змінено.
vault-rotate-success = Сховище перешифровано під новим майстер-ключем (збережено користувацьких записів: { $count }).
vault-rotate-next-step = Далі: встановіть LIBREFANG_VAULT_KEY у нове значення перед перезапуском демона.

# --- Cron ---
cron-created = Створено Cron-завдання: { $id }
cron-create-failed = Не вдалося створити Cron-завдання: { $error }
cron-deleted = Cron-завдання { $id } видалено.
cron-delete-failed = Не вдалося видалити Cron-завдання: { $error }
cron-toggled = Cron-завдання { $id } { $action ->
    [enable] увімкнен
    *[disable] вимкнен
}о.
cron-toggle-failed = Не вдалося { $action ->
    [enable] увімкнути
    *[disable] вимкнути
} Cron-завдання: { $error }

# --- Automation ---
automation-workflow-none = Немає зареєстрованих воркфлоу.
automation-workflow-file-not-found = Файл воркфлоу не знайдено: { $path }
automation-workflow-read-error = Помилка при зчитуванні файлу воркфлоу: { $error }
automation-workflow-invalid-json = Некоректний JSON: { $error }
automation-workflow-created = Воркфлоу успішно створено!
automation-workflow-created-id =   ID: { $id }
automation-workflow-create-failed = Не вдалося створити воркфлоу: { $error }
automation-workflow-completed = Воркфлоу завершено!
automation-workflow-run-id =   ID запуску: { $id }
automation-workflow-still-running = Воркфлоу запущено; він ще виконується.
automation-workflow-failed = Помилка воркфлоу: { $error }
automation-trigger-none = Немає зареєстрованих тригерів.
automation-trigger-invalid-pattern = Некоректний JSON шаблону: { $error }
automation-trigger-created = Тригер успішно створено!
automation-trigger-created-id =   ID тригера: { $id }
automation-trigger-created-agent =   ID агента:   { $agent_id }
automation-trigger-created-target =   Ціль:     { $target }
automation-trigger-create-failed = Не вдалося створити тригер: { $error }
automation-trigger-deleted = Тригер { $id } видалено.
automation-trigger-delete-failed = Не вдалося видалити тригер: { $error }
automation-trigger-get-failed = Не вдалося отримати тригер: { $error }
automation-trigger-update-failed = Не вдалося оновити тригер: { $error }
automation-trigger-updated = Тригер { $id } оновлено.
automation-trigger-toggle-failed = Не вдалося { $action ->
    [enable] увімкнути
    *[disable] вимкнути
} тригер: { $error }
automation-trigger-toggled = Тригер { $id } { $action ->
    [enable] увімкнен
    *[disable] вимкнен
}о.
automation-trigger-info-id = ID тригера:    { $id }
automation-trigger-info-agent = ID агента:      { $id }
automation-trigger-info-pattern = Шаблон:       { $pattern }
automation-trigger-info-prompt = Промпт:        { $prompt }
automation-trigger-info-enabled = Увімкнено:       { $enabled }
automation-trigger-info-fires = Кількість запусків:    { $count }
automation-trigger-info-max-fires = Макс. запусків:     { $count }
automation-trigger-info-target = Агент цілі:  { $agent }
automation-trigger-info-cooldown = Кулдаун:      { $secs }с
automation-trigger-info-session = Режим сесії:  { $mode }
automation-unlimited = без обмежень
automation-cron-none = Немає запланованих завдань.

label-header-steps = КРОКИ
label-header-trigger-id = ID ТРИГЕРА
label-header-agent-id = ID АГЕНТА
label-header-fires = ЗАПУСКИ
label-header-pattern = ШАБЛОН
label-header-schedule = РОЗКЛАД
label-header-prompt = ПРОМПТ

# --- Approvals ---
approval-responded = Апрув { $id } { $action }о.
approval-failed = Не вдалося { $action } апрув: { $error }

# --- Memory ---
memory-set = Встановлено { $key } для агента '{ $agent }'.
memory-set-failed = Не вдалося встановити пам'ять: { $error }
memory-deleted = Видалено ключ '{ $key }' для агента '{ $agent }'.
memory-delete-failed = Не вдалося видалити пам'ять: { $error }

# --- Devices ---
section-device-pairing = Пейринг пристроїв
device-scan-qr = Відскануйте цей QR-код за допомогою мобільного додатка LibreFang:
device-removed = Пристрій { $id } видалено.
device-remove-failed = Не вдалося видалити пристрій: { $error }

# --- Webhooks ---
webhook-created = Вебхук створено: { $id }
webhook-create-failed = Не вдалося створити вебхук: { $error }
webhook-deleted = Вебхук { $id } видалено.
webhook-delete-failed = Не вдалося видалити вебхук: { $error }
webhook-test-ok = Тестове корисне навантаження для вебхуку { $id } успішно надіслано.
webhook-test-failed = Не вдалося протестувати вебхук: { $error }

# --- Models ---
model-set-success = Модель за замовчуванням встановлена на: { $model }
model-set-failed = Не вдалося встановити model: { $error }
model-no-catalog = У каталозі немає моделей.
section-select-model = Виберіть модель
model-out-of-range = Номер поза діапазоном (1-{ $max })
model-none-found = Моделей не знайдено.
model-prompt-selection =   Введіть номер або ID моделі: 

# --- Config ---
config-no-file = Файл конфігурації не знайдено
config-no-file-fix = Спочатку виконайте `librefang init`
config-read-failed = Не вдалося прочитати конфігурацію: { $error }
config-parse-error = Помилка парсингу конфігурації: { $error }
config-parse-fix = Виправте синтаксис вашого config.toml або виконайте `librefang config edit`
config-parse-fix-alt = Спочатку виправте синтаксис вашого config.toml
config-key-not-found = Ключ не знайдено: { $key }
config-key-path-not-found = Шлях до ключа не знайдено: { $key }
config-empty-key = Порожній ключ
config-section-not-scalar = '{ $key }' є розділом, а не скаляром
config-section-not-scalar-fix = Використовуйте крапкову нотацію: { $key }.field_name
config-parent-not-table = Батьківський елемент для '{ $key }' не є таблицею
config-serialize-failed = Не вдалося серіалізувати конфігурацію: { $error }
config-write-failed = Не вдалося записати конфігурацію: { $error }
config-set-kv = Встановлено { $key } = { $value }
config-removed-key = Видалено ключ: { $key }
config-no-key = Ключ не надано. Скасовано.
config-saved-key = Збережено { $env_var } у ~/.librefang/.env
config-save-key-failed = Не вдалося зберегти ключ: { $error }
config-removed-env = Видалено { $env_var } з ~/.librefang/.env
config-remove-key-failed = Не вдалося видалити ключ: { $error }
config-env-not-set = { $env_var } не встановлено
config-set-key-hint = Встановіть його: librefang config set-key { $provider }
config-update-key-hint = Оновіть ключ: librefang config set-key { $provider }
config-no-file-found = Не знайдено конфігурації за шляхом: { $path }
config-run-init-hint = Виконайте `librefang init`, щоб створити її.
config-read-error = Помилка читання конфігурації: { $error }
config-editor-exit = Редактор завершив роботу з кодом: { $status }
config-editor-open-fail = Не вдалося відкрити редактор '{ $editor }': { $error }
config-editor-env-hint = Встановіть змінну оточення $EDITOR на бажаний редактор.
config-val-exceeds-i64 = значення { $value } перевищує i64::MAX ({ $max }); TOML не може зберігати беззнакові цілі числа вище цієї межі
config-invalid-integer = '{ $raw }' не є коректним цілим числом
config-paste-api-key-prompt =   Вставте ваш API-ключ { $provider }: 
config-testing-key =   Тестування ключа... 
config-testing-provider-key =   Тестування { $provider } ({ $env_var })... 
config-test-ok = ОК
config-test-failed = ПОМИЛКА (401/403)
config-test-unverified = не вдалося підтвердити (може все одно працювати)


# --- Hand commands ---
hand-install-deps-success = Залежності для Hands '{ $id }' встановлено.
hand-install-deps-dep-failed = { $key } (статус: { $status }): { $message }
hand-install-deps-dep-still-missing = { $key }: обов'язкова залежність досі відсутня
hand-paused = Екземпляр Hands '{ $label } (екземпляр: { $instance_id })' призупинено.
hand-resumed = Екземпляр Hands '{ $label } (екземпляр: { $instance_id })' відновлено.

# --- Daemon notify ---

# --- System info ---
section-system-info = Системна інформація LibreFang

# --- Uninstall ---
uninstall-warning = Це повністю видалить LibreFang з вашої системи.
uninstall-remove-data-kept =   • Видалити дані в { $path } (зберегти файли конфігурації)
uninstall-remove-all =   • Видалити { $path }
uninstall-remove-binary =   • Видалити бінарний файл: { $path }
uninstall-remove-cargo-binary =   • Видалити бінарний файл cargo: { $path }
uninstall-remove-autostart =   • Видалити записи автозапуску (якщо є)
uninstall-clean-path =   • Очистити PATH у конфігураціях оболонки (якщо є)
uninstall-confirm-prompt =   Введіть 'uninstall' для підтвердження: 
uninstall-goodbye = LibreFang було видалено. Бувайте!
uninstall-cancelled = Скасовано.
uninstall-stopping-daemon = Зупинка запущеного демона...
uninstall-removed = Видалено { $path }
uninstall-remove-failed = Не вдалося видалити { $path }: { $error }
uninstall-removed-data-kept = Дані видалено (файли конфігурації збережено)
uninstall-removed-autostart-win = Видалено запис автозапуску з реєстру Windows
uninstall-removed-launch-agent = Видалено macOS launch agent
uninstall-remove-launch-fail = Не вдалося видалити launch agent: { $error }
uninstall-removed-autostart-linux = Видалено Linux autostart запис
uninstall-remove-autostart-fail = Не вдалося видалити autostart запис: { $error }
uninstall-removed-systemd = Видалено службу користувача systemd
uninstall-remove-systemd-fail = Не вдалося видалити службу systemd: { $error }
uninstall-cleaned-path = Очищено PATH від { $path }
uninstall-cleaned-path-win = Очищено PATH в користувацькому оточенні Windows

# --- Reset ---
reset-success = Видалено { $path }
reset-fail = Не вдалося видалити { $path }: { $error }

# --- Logs ---
log-following = --- Стеження за { $path } (Ctrl+C для зупинки) ---

# --- Extracted from Rust sources ---
init-error-create-data-dir = Помилка створення директорії даних: { $error }
init-upgrade-existing = Виявлено наявне встановлення — виконується оновлення для збереження ваших налаштувань.
init-upgrade-fresh-hint = Щоб почати спочатку, видаліть ~/.librefang/config.toml та запустіть `librefang init` знову.
init-upgrade-no-config = Немає чого оновлювати — config.toml не знайдено. Спочатку запустіть `librefang init`.
init-upgrade-registry-synced = Реєстр синхронізовано
init-upgrade-registry-failed = Помилка синхронізації реєстру (проблема з мережею?) — продовжуємо з кешованим вмістом
init-upgrade-config-up-to-date = Конфігурація вже актуальна — нових полів не додано
init-upgrade-sections-added = Додано { $count } нових розділів конфігурації:
init-upgrade-legacy-openclaw = Виявлено застаріле встановлення ~/.openclaw.
init-upgrade-legacy-openclaw-hint = Виконайте `librefang migrate --from openclaw`, щоб перенести ваші дані.
init-upgrade-approval-warning = Ваш список require_approval містить лише "shell_exec". Файлові операції (file_write, file_delete) тепер вимагають схвалення за замовчуванням.
init-upgrade-approval-hint = Щоб увімкнути: додайте "file_write" та "file_delete" до require_approval у config.toml
init-upgrade-success-summary = Оновлення завершено!
init-upgrade-title = Оновлення встановлення LibreFang
init-upgrade-progress-label = Оновлення
init-upgrade-backing-up = Резервне копіювання конфігурації
init-upgrade-backup-success = Резервну копію конфігурації збережено у backups/{ $name }
init-upgrade-syncing-registry = Синхронізація реєстру
init-upgrade-initializing-vault-git = Ініціалізація сховища/git
init-upgrade-merging-config = Об'єднання полів конфігурації
init-upgrade-failed-read = Оновлення перервано: не вдалося прочитати config.toml: { $error }
init-upgrade-failed-parse = Оновлення перервано: не вдалося розібрати config.toml: { $error }
init-upgrade-backup-saved-hint = Вашу оригінальну конфігурацію було збережено у backups/{ $name }
init-upgrade-failed-parse-template = Оновлення перервано: не вдалося розібрати шаблон конфігурації за замовчуванням: { $error }
init-upgrade-failed-write = Оновлення перервано: не вдалося записати конфігурацію: { $error }
init-upgrade-steps-complete = Кроки оновлення завершено
label-backup = Бекап
label-new-fields = Нові поля

auth-chatgpt-device-requested = Запитано автентифікацію пристрою.
auth-chatgpt-device-open-url = Відкрийте цю URL-адресу в будь-кому браузері:\n  { $url }\n
auth-chatgpt-device-one-time-code = Введіть цей одноразовий код:\n  { $code }\n
auth-chatgpt-device-do-not-share = Не діліться цим кодом.
auth-chatgpt-device-waiting = Очікування авторизації...
auth-chatgpt-switching-browser = \nПеремикання на стандартний процес входу через браузер...\n
auth-chatgpt-opening-browser = Відкриття браузера для автентифікації OpenAI...
auth-chatgpt-open-manually-hint = Якщо браузер не відкрився, відвідайте:\n  { $url }\n
auth-chatgpt-open-browser-failed = Не вдалося автоматично відкрити браузер: { $error }
auth-chatgpt-open-manually = Будь ласка, відкрийте вручну: { $url }
auth-chatgpt-tokens-saved = \nТокени ChatGPT збережено в { $path }
auth-chatgpt-detecting-model = Визначення найкращої доступної моделі...
auth-chatgpt-selected-model = Вибрана модель: { $model }
auth-chatgpt-config-updated = config.toml оновлено: provider = "chatgpt", model = "{ $model }"
auth-chatgpt-starting-flow = Запуск процесу автентифікації ChatGPT...\n
auth-chatgpt-complete = Автентифікацію ChatGPT завершено.
auth-chatgpt-failed = Помилка автентифікації ChatGPT: { $error }

auth-pool-config-not-array = config.toml `credential_pools` існує, але не є масивом таблиць
auth-pool-daemon-error-fallback = Демон повернув HTTP { $status } — перехід до перегляду config.toml
auth-pool-daemon-connect-fallback = Не вдалося зробити запит до демона на { $url }: { $error } — перехід до перегляду config.toml
auth-pool-no-config-offline = Немає конфігурації в { $path } і демон не запущений.
auth-pool-config-load-failed = Не вдалося завантажити конфігурацію: { $error }
auth-pool-none-configured = Не налаштовано жодного пулу облікових даних.
auth-pool-invalid-env-name = `{ $env_var }` не є коректним ім'ям змінної оточення. Очікуються великі літери, цифри та підкреслення (наприклад, OPENAI_API_KEY_2).
auth-pool-env-empty = змінна оточення `{ $env_var }` встановлена, але порожня.
auth-pool-env-empty-fix = Встановіть її у ваш API-ключ перед додаванням запису до пулу, наприклад:\n  export { $env_var }=sk-…\nПотім повторіть спробу.
auth-pool-env-not-set = змінна оточення `{ $env_var }` не встановлена в поточному шеллі.
auth-pool-env-not-set-fix = Експортуйте її перед додаванням запису до пулу, наприклад:\n  export { $env_var }=sk-…\nПотім повторіть спробу. (Демон зчитуватиме її зі свого власного оточення під час запуску — переконайтеся, що вона експортована і там.)
auth-pool-keys-not-array = Пул для `{ $provider }` має поле `keys`, яке не є масивом таблиць.
auth-pool-key-duplicate = Ключ зі змінною оточення `{ $env_var }` уже існує в пулі для провайдера `{ $provider }`.
auth-pool-key-added = Додано ключ `{ $label }` (env={ $env_var }, priority={ $priority }) до пулу для `{ $provider }`. Перезапустіть демона або оновіть конфігурацію для застосування.
auth-pool-not-configured = Не налаштовано жодного пулу облікових даних для провайдера `{ $provider }`.
auth-pool-no-keys-field = Пул для `{ $provider }` не має масиву ключів.
auth-pool-key-not-found = Не знайдено ключа зі змінною оточення `{ $env_var }` у пулі для `{ $provider }`.
auth-pool-key-removed-pool-empty = Вилучено ключ `{ $env_var }` з пулу для `{ $provider }`. Тепер пул порожній і його було повністю видалено. Перезапустіть демона або оновіть конфігурацію для застосування.
auth-pool-key-removed = Вилучено ключ `{ $env_var }` з пулу для `{ $provider }`. Перезапустіть демона або оновіть конфігурацію для застосування.
auth-pool-unknown-strategy = Невідома стратегія `{ $strategy }`. Допустимі: fill_first, round_robin, random, least_used.
auth-pool-strategy-set = Встановлено стратегію пулу для `{ $provider }` на `{ $strategy }`. Перезапустіть демона або оновіть конфігурацію для застосування.
vault-empty = Сховище порожнє.
vault-stored-count = Збережені облікові дані ({ $count }):

# --- Scanned & Extracted keys ---
# init.rs
init-upgrade-failed-create-backups-dir = Не вдалося створити директорію бекапів: { $error }
init-upgrade-failed-backup-config = Не вдалося створити бекап конфігурації: { $error }
init-error-write-config-example = Не вдалося записати config.example.toml: { $error }

# acp.rs
acp-attached-uds = librefang acp: приєднано до демона (UDS { $path })
acp-attached-pipe = librefang acp: приєднано до демона (іменований канал)
acp-in-process = librefang acp: запуск вбудованого ядра (демона не виявлено)
acp-error-boot-kernel = Не вдалося запустити ядро: { $error }
acp-error-resolve-agent = Не вдалося розпізнати агента '{ $name }': { $error }
acp-error-server = Помилка сервера ACP: { $error }
acp-error-uds-connect = Помилка підключення ACP UDS за шляхом { $path }: { $error }
acp-error-pipe-connect = Помилка підключення до іменованого каналу ACP { $name }: { $error }
acp-error-agent-attached = ACP-слухач запущеного демона обслуговує лише агента '{ $default }', тож '--agent { $name }' не можна застосувати, поки він працює; приберіть --agent або зупиніть демон, щоб запустити '{ $name }' у процесі


# auth.rs
auth-write-failed = Не вдалося записати { $path }: { $error }
auth-password-empty = Пароль не може бути порожнім.
auth-passwords-mismatch = Паролі не збігаються.
auth-password-hash-failed = Не вдалося захешувати пароль: { $error }
vault-enter-value-prompt = Введіть значення для { $key }: 
auth-enter-password-prompt = Введіть пароль: 
auth-confirm-password-prompt = Підтвердіть пароль: 

# agent.rs
agent-spawn-choose-target-or-template = Виберіть або позиційну ціль, або `--template`, але не обидва.
agent-spawn-choose-target-or-template-fix = Використовуйте `librefang spawn coder` або `librefang spawn --template agents/custom/my-agent.toml`.
agent-spawn-name-requires-template = `--name` вимагає імені темплейту або шляху до маніфесту.
agent-spawn-name-requires-template-fix = Використовуйте `librefang spawn coder --name backend-coder` або `librefang spawn --template path/to/agent.toml --name backend-coder`.
agent-spawn-dry-run-requires-template = Холостий запуск потребує імені темплейту або шляху до маніфесту.
agent-spawn-dry-run-requires-template-fix = Використовуйте `librefang spawn coder --dry-run` or `librefang spawn --template path/to/agent.toml --dry-run`.
agent-spawn-template-or-path-not-found = Темплейт або шлях до маніфесту не знайдено: { $target }
agent-spawn-template-or-path-not-found-fix = Запустіть `librefang agent new`, щоб переглянути темплейти, або вкажіть правильний шлях до маніфесту.
agent-manifest-parse-failed = Не вдалося розібрати маніфест агента з { $source }: { $error }
agent-manifest-parse-failed-fix = Перевірте синтаксис TOML маніфесту та обов'язкові поля.
agent-manifest-serialize-failed = Не вдалося серіалізувати оновлений маніфест: { $error }
agent-dry-run-title = Холостий запуск агента
agent-dry-run-success = Маніфест успішно розібрано. Жодного агента не було створено.
agent-delete-warning-text = УВАГА: Видалення агента "{ $name }" назавжди вилучить його канонічний UUID
    та всі пов'язані спогади й сесії.
    Цю дію неможливо скасувати.
label-confirm-prompt = Підтвердити?
label-aborted = Скасовано.
agent-delete-no-uuid = Не знайдено запису канонічного UUID для імені агента '{ $name }' — немає чого видаляти.
agent-deleted-success = Агента "{ $name }" видалено (канонічний UUID очищено).
agent-delete-failed-with-reason = Не вдалося видалити агента: { $error }
agent-reset-uuid-warning-text = УВАГА: Скидання канонічного UUID для "{ $name }" призведе до втрати зв'язку з усіма сесіями
    та спогадами, пов'язаними з поточним UUID. Наступний запуск під цим
    іменем розпочнеться з новим UUID. Цю дію неможливо скасувати.
agent-reset-uuid-success = Канонічний UUID для "{ $name }" скинуто (був { $previous }).
agent-reset-uuid-failed-with-reason = Не вдалося скинути канонічний UUID: { $error }
agent-reset-uuid-not-found = Не знайдено запису канонічного UUID для імені агента '{ $name }'.
agent-merge-history-not-implemented = merge-history ще не реалізовано (слідкуючий тикет #4614).
    Перепризначення сесій / спогадів з { $from } до канонічного UUID
    для агента "{ $name }" вимагає крос-табличного SQL-втручання в субстрат
    пам'яті, що відстежується окремо.
agent-set-model-success = Для агента { $id } встановлено модель { $value }.
agent-set-model-failed-with-reason = Не вдалося встановити модель: { $error }
agent-set-no-daemon = Запущеного демона не знайдено. Запустіть його за допомогою: librefang start
agent-set-unknown-field = Невідоме поле: { $field }. Підтримувані поля: model, temperature, max_tokens, top_p, frequency_penalty, presence_penalty, top_k, min_p, repeat_penalty, context_window, max_output_tokens
agent-set-field-success = Для агента { $id } поле { $field } встановлено у { $value }.
agent-new-no-templates = Не знайдено темплейтів агентів
agent-new-no-templates-fix = Запустіть `librefang init`, щоб налаштувати директорію агентів
agent-new-template-not-found = Темплейт '{ $name }' не знайдено
agent-new-template-not-found-fix = Запустіть `librefang agent new`, щоб переглянути доступні темплейти
agent-new-choose-template-prompt =   Оберіть темплейт [1]: 
agent-sessions-none-active = Немає активних сесій.
agent-sessions-none-found = Сесій не знайдено.
message-invalid-session-id = Некоректний UUID сесії: { $value }
message-invalid-session-id-fix = Передайте UUID наявної сесії цього агента або не вказуйте --session-id, щоб використати його канонічну сесію. Перелік доступний через `librefang sessions <agent>`.

label-source = Джерело
label-name = Ім'я
label-captured = Зафіксовано
label-module = Модуль
label-tools = Інструменти
label-tags = Теги
label-description = Опис

# daemon.rs
daemon-first-run-setup = Виявлено перший запуск — виконується швидке налаштування...
daemon-config-not-found = Файл конфігурації не знайдено: { $path }
daemon-config-not-found-fix = Запустіть `librefang init`, щоб створити конфігурацію за замовчуванням у ~/.librefang/config.toml, або перевірте шлях у --config.
daemon-log-file-not-found = Файл логів не знайдено
daemon-log-file-not-found-fix = Очікувався за шляхом: { $path }
daemon-log-not-found-showing-tui = Лог демона не знайдено; показуємо лог TUI за шляхом { $path }

# hand.rs
hand-install-error-no-toml = Помилка: HAND.toml не знайдено в { $path }
hand-install-error-read-toml = Помилка читання { $path }: { $error }
hand-error-prefix = Помилка: { $error }
hand-installed-success = Встановлено Hands: { $name } ({ $id })
hand-activate-hint = Використовуйте `librefang hand activate { $id }`, щоб запустити його.
hand-none-available = Немає доступних Hands.
hand-list-activate-hint =
    Використовуйте `librefang hand activate <id>`, щоб активувати Hands.
hand-none-active = Немає активних Hands.
label-hand = Hands
label-instance = Інстанс
label-agent = Агент
hand-status-title = Статус Hands
hand-chat-quit-hint = (введіть /quit для виходу)
hand-chat-prompt-you = ви >
label-status-inactive = неактивний
hand-not-found = Не знайдено активного або встановленого Hands для '{ $id }'.
hand-activated-success = Hands '{ $id }' активовано (інстанс: { $instance }, агент: { $agent })
hand-activate-failed = Не вдалося активувати Hands '{ $id }': { $error }
hand-deactivated-success = Hands '{ $id }' деактивовано.
label-failed-reason = Помилка: { $error }
hand-no-active-instance = Не знайдено активного інстансу для Hands '{ $id }'.
hand-info-not-found = Hands не знайдено: { $error }
hand-no-settings = Hands '{ $id }' не має конфігурованих налаштувань.
hand-settings-title = Налаштування для '{ $id }'
hand-setting-default-marker = (за замовчуванням)
hand-setting-value-ignored = збережене значення "{ $value }" недійсне для цього налаштування та проігноровано
hand-settings-unknown-keys = Збережені ключі, не оголошені цим Hands, проігноровано: { $keys }
hand-set-setting-success = Встановлено { $key }={ $value } для Hands '{ $id }'.
hand-reloaded-summary = Перезавантажено Hands: { $added } додано, { $updated } оновлено, всього { $total }.

# mcp_cmds.rs
mcp-catalog-unknown-entry = Невідомий елемент каталогу MCP: '{ $name }'
mcp-catalog-available-header =
    Доступні сервери MCP (каталог):
mcp-failed-read-config = Не вдалося прочитати { $path }: { $error }
mcp-invalid-toml = { $path } не є коректним файлом TOML: { $error }
mcp-already-configured = Сервер MCP '{ $name }' уже налаштований. Спочатку запустіть `librefang mcp remove { $name }`, якщо хочете перевстановити.
mcp-failed-write-config = Не вдалося записати config.toml: { $error }
mcp-add-credentials-hint =
    Щоб додати облікові дані:
mcp-get-it-here =   Отримайте тут: { $url }
mcp-not-configured = Сервер MCP '{ $name }' не налаштований
mcp-failed-update-config = Не вдалося оновити config.toml: { $error }
mcp-removed-success = { $name } видалено.
mcp-catalog-no-matches = Не знайдено елементів каталогу MCP, що відповідають '{ $query }'.
mcp-catalog-none-available = Немає доступних елементів каталогу MCP.
mcp-catalog-summary =   { $total } елементів каталогу ({ $installed } встановлено)
mcp-catalog-install-hint =   Використовуйте `librefang mcp add <id>`, щоб встановити сервер MCP.
mcp-none-configured = Немає налаштованих серверів MCP.
mcp-list-catalog-hint =   Використовуйте `librefang mcp catalog`, щоб переглянути список доступних для встановлення серверів.
mcp-vault-set-hint =   librefang vault set { $name }  # { $help }
mcp-header-name = назва
mcp-header-template-id = id_шаблону
mcp-header-transport = транспорт
mcp-header-details = деталі

# monitoring.rs
monitoring-audit-reset-destructive = скидання аудиту є руйнівним — запустіть знову з `--confirm` для продовження
monitoring-db-not-found = базу даних не знайдено за шляхом { $path }
monitoring-db-open-failed = не вдалося відкрити { $path }: { $error }
monitoring-db-truncate-failed = не вдалося очистити audit_entries: { $error }
monitoring-audit-reset-anchor-deleted = , видалено якір за шляхом { $path }
monitoring-audit-reset-anchor-none =  (немає якірного файлу для видалення)
monitoring-audit-reset-success = Скинуто слід аудиту: вилучено { $count } рядків з audit_entries{ $anchor_detail }.
monitoring-audit-reset-would-header =   Буде виконано:
monitoring-audit-reset-would-delete =     1. ВИДАЛЕНО всі рядки з `audit_entries` у { $path }
monitoring-audit-reset-would-remove-anchor =     2. Вилучено якірний файл { $path }
monitoring-audit-reset-would-restart =   Ланцюг Меркла розпочнеться заново з наступної події аудиту.
monitoring-daemon-running-error = демон запущений за адресою { $url }; відмовлено у зміні бази даних аудиту
monitoring-daemon-running-error-fix = спочатку зупиніть демона: `librefang stop`
monitoring-anchor-remove-failed = не вдалося вилучити якір { $path }: { $error }
monitoring-audit-reset-seed-fresh = Наступний запуск демона створить свіжий ланцюг Меркла з поточного кінця.
monitoring-audit-reanchor-verified = Ланцюг аудиту перевіряється — відновлювати нічого.
monitoring-audit-reanchor-diagnose-failed = не вдалося прочитати ланцюг аудиту: { $error }
monitoring-audit-reanchor-break = Розрив ланцюга на seq { $seq } ({ $kind }): очікувалося { $expected }, знайдено { $found }.
monitoring-audit-reanchor-counts = { $rows_before } рядк(ів) у audit_entries: { $surviving } до розриву й далі перевіряються, { $severed } від розриву й вище буде заархівовано та вилучено.
monitoring-audit-reanchor-would-header =   Буде зроблено:
monitoring-audit-reanchor-would-archive =     1. Заархівувати { $severed } відокремлених рядк(ів) як JSON Lines у { $path }
monitoring-audit-reanchor-would-delete =     2. Вилучити ці { $severed } рядк(ів) із `audit_entries` у { $path }
monitoring-audit-reanchor-would-marker =     3. Додати запис ChainReanchored, пов'язаний з останнім вцілілим рядком, із SHA-256 архіву
monitoring-audit-reanchor-would-anchor =     4. Перезаписати файл якоря { $path }
monitoring-audit-reanchor-dry-run = audit reanchor змінює журнал аудиту — запустіть повторно з `--confirm`, щоб продовжити
monitoring-audit-reanchor-failed = audit reanchor не вдався: { $error }
monitoring-audit-reanchor-success = Ланцюг аудиту відновлено: відокремлено { $severed } рядк(ів) від seq { $seq }, маркер записано на seq { $marker }, залишилося { $rows } рядк(ів).
monitoring-audit-reanchor-archive = Відокремлені рядки збережено у { $path } (sha256 { $digest }).
monitoring-audit-reanchor-verify-hint = Запустіть демона й виконайте `librefang security verify`, щоб підтвердити цілісність ланцюга.

# skill.rs
skill-install-progress = Встановлення { $source }

# system.rs
migrate-error-home-dir = Помилка: не вдалося визначити домашню директорію
migrate-start-msg = Міграція з { $source } ({ $path })...
migrate-dry-run-hint =   (холостий запуск — жодних змін не буде внесено)
migrate-progress-label = Виконання міграції
migrate-complete-msg = Міграцію завершено
migrate-warn-report-save-failed = Попередження: не вдалося зберегти звіт міграції: { $error }
migrate-report-saved =
      Звіт збережено за шляхом: { $path }
migrate-failed-msg = Міграція завершилась невдачею: { $error }

# maintenance.rs
maintenance-service-install-root-error = Запущено від імені root — службу буде встановлено для облікового запису root, а не для вашого користувача. Запустіть без sudo.
maintenance-service-unsupported = Автозапуск служби не підтримується на цій платформі.
maintenance-failed-create-dir = Не вдалося створити { $path }: { $error }
maintenance-failed-write-file = Не вдалося записати { $path }: { $error }
maintenance-wrote-file = Записано { $path }
maintenance-systemctl-reload-failed = помилка виконання systemctl --user daemon-reload
maintenance-service-enabled = Службу увімкнено (запуститься при наступному вході в систему)
maintenance-service-start-hint = Запустіть зараз за допомогою: systemctl --user start librefang.service
maintenance-service-linger-hint = Для серверів без графічної оболонки також виконайте: loginctl enable-linger
maintenance-systemctl-enable-failed = помилка виконання systemctl --user enable librefang.service
maintenance-launchagent-loaded = LaunchAgent завантажено (запускатиметься при вході в систему та зараз)
maintenance-service-install-system-hint = Якщо потрібна служба, що запускається під час завантаження, а не після входу, скористайтеся: sudo librefang service install --system
maintenance-service-system-needs-root = --system записує до /Library/LaunchDaemons, що вимагає прав root.
maintenance-service-system-sudo-hint = Повторіть із sudo: sudo librefang service install --system
maintenance-service-system-macos-only = --system встановлює LaunchDaemon для macOS і не реалізований на цій платформі.
maintenance-service-system-linux-hint = У NixOS використовуйте модуль services.librefang; в інших дистрибутивах Linux створіть системний unit у /etc/systemd/system/ або залиште користувацьку службу, яку створює `librefang service install`.
maintenance-service-system-no-sudo-user = Не вдалося визначити, від якого облікового запису має працювати демон: SUDO_USER не встановлено, тож це схоже на прямий вхід під root, а не на sudo.
maintenance-service-system-chown-failed = Не вдалося передати { $user } право власності на { $path }: { $error }
maintenance-service-system-agent-conflict = За шляхом { $path } уже встановлено LaunchAgent для користувача. Він має ту саму мітку ai.librefang.daemon і той самий каталог стану, що й завантажуваний під час запуску LaunchDaemon, тож встановлення обох залишить агент, який після кожного входу падає і перезапускається.
maintenance-service-system-agent-conflict-fix = Спершу видаліть його від власного облікового запису, а не через sudo: librefang service uninstall
maintenance-service-system-chmod-failed = Не вдалося встановити права на { $path }: { $error }
maintenance-launchdaemon-loaded = LaunchDaemon завантажено — запускається під час завантаження та працює від імені { $user }
maintenance-launchdaemon-removed = LaunchDaemon вилучено
maintenance-launchdaemon-remove-failed = Не вдалося вилучити plist LaunchDaemon: { $error }
maintenance-launchdaemon-not-found = LaunchDaemon не знайдено — нічого вилучати.
maintenance-launchdaemon-status-registered = Зареєстровано LaunchDaemon, що запускається під час завантаження
maintenance-launchdaemon-status-not-registered = LaunchDaemon для запуску під час завантаження не зареєстровано (демон запускається лише після входу).
maintenance-status-label-daemon-loaded =   LaunchDaemon завантажено
maintenance-launchctl-load-failed = помилка виконання launchctl load: { $error }
maintenance-launchctl-run-failed = Не вдалося запустити launchctl: { $error }
maintenance-windows-startup-added = Додано до автозавантаження Windows (HKCU\Software\Microsoft\Windows\CurrentVersion\Run)
maintenance-windows-registry-write-failed = Не вдалося записати до реєстру Windows: { $error }
maintenance-windows-reg-run-failed = Не вдалося запустити reg.exe: { $error }
maintenance-systemd-removed = Вилучено користувацьку службу systemd
maintenance-systemd-remove-failed = Не вдалося вилучити файл служби: { $error }
maintenance-systemd-not-found = Користувацької служби systemd не знайдено — немає чого вилучати.
maintenance-launchagent-removed = Вилучено LaunchAgent
maintenance-launchagent-remove-failed = Не вдалося вилучити файл plist: { $error }
maintenance-launchagent-not-found = LaunchAgent не знайдено — немає чого вилучати.
maintenance-windows-startup-removed = Вилучено з автозавантаження Windows
maintenance-windows-startup-not-found = Запису автозавантаження не знайдено — немає чого вилучати.
maintenance-systemd-status-registered = Користувацьку службу systemd зареєстровано
maintenance-status-label-enabled =   Увімкнено
maintenance-status-label-active =   Активно
maintenance-systemd-status-not-registered = Користувацьку службу systemd не зареєстровано.
maintenance-service-install-hint = Запустіть `librefang service install`, щоб налаштувати її.
maintenance-launchagent-status-registered = LaunchAgent зареєстровано
maintenance-status-label-loaded =   Завантажено
maintenance-launchagent-status-not-registered = LaunchAgent не зареєстровано.
maintenance-windows-status-registered = Запис автозавантаження Windows зареєстровано
maintenance-windows-status-not-registered = Запис автозавантаження не зареєстровано.
reset-confirm-message =   Це видалить всі дані в { $path }
      Включаючи: конфігурацію, базу даних, маніфести агентів, облікові дані.
reset-confirm-prompt =   Ви впевнені? Введіть 'yes' для підтвердження: 
reset-not-needed = Немає чого скидати — { $path } не існує.
maintenance-update-section = Оновлення
maintenance-update-error-exe-path = Не вдалося визначити шлях до поточного виконуваного файлу: { $error }
maintenance-update-error-check-release = Не вдалося перевірити останній реліз: { $error }
maintenance-update-warn-resolve-release = Не вдалося визначити останній опублікований реліз: { $error }
maintenance-update-warn-resolve-release-fix = Спробуйте пізніше або передайте `--version <tag>`, щоб вказати конкретний реліз.
maintenance-update-available = Доступний новіший опублікований реліз: { $tag }
maintenance-update-run-hint = Запустіть `librefang update`, щоб встановити його.
maintenance-update-same-core = Опублікований реліз { $tag } використовує ту саму версію ядра CLI, що й поточний виконуваний файл ({ $current }).
maintenance-update-same-core-hint = Запустіть `librefang update`, якщо хочете отримати останню опубліковану збірку для цієї версії.
maintenance-update-ahead = Поточна версія виконуваного файлу { $current } випереджає опублікований реліз { $tag }.
maintenance-update-compare-unknown = Не вдалося порівняти поточну версію виконуваного файлу з тегом релізу { $tag }.
maintenance-update-compare-unknown-hint = Якщо вам потрібен саме цей реліз, запустіть `librefang update --version <tag>`.
maintenance-update-unable-to-determine = Не вдалося визначити наявність оновлення.
maintenance-update-unable-to-determine-hint = Спробуйте пізніше, коли сервіс GitHub Releases буде доступним.
maintenance-update-cannot-compare-safely = Не вдалося безпечно порівняти поточний виконуваний файл з тегом релізу { $tag }.
maintenance-update-cannot-compare-safely-hint = Запустіть знову як `librefang update --version { $tag }`, щоб встановити його явно.
maintenance-update-windows-daemon-running-error = Перед оновленням у Windows зупиніть працюючого демона.
maintenance-update-windows-daemon-running-error-fix = Виконайте `librefang stop`, потім `librefang update`, а тоді `librefang start`.
maintenance-update-cli-success = Локальний LibreFang CLI оновлено.
maintenance-update-merging-config-defaults = Об'єднання нових налаштувань конфігурації за замовчуванням...
maintenance-update-restart-daemon-hint = Якщо демон запущений, перезапустіть його за допомогою `librefang restart`.
maintenance-update-background-launched = Оновлення запущено у фоновому режимі.
maintenance-update-background-hint-terminal = Після завершення оновлення відкрийте новий термінал та запустіть `librefang --version`.
maintenance-update-background-hint-restart = Якщо демон запущений, перезапустіть його після завершення оновлення.
maintenance-update-failed-error = Помилка оновлення: { $error }
maintenance-update-cargo-blocked = Цей виконуваний файл було встановлено через cargo. Запуск `cargo install` зсередини активного виконуваного файлу навмисно заблокований.
maintenance-update-unofficial-path = Автоматичне оновлення підтримує лише офіційний шлях встановлення ({ $path }). Цей виконуваний файл запущено з іншого місця.
maintenance-update-package-manager-hint = Якщо цей файл було встановлено через інший менеджер пакетів, оновіть його за допомогою цього менеджера.

# doctor_cmd.rs
doctor-check-librefang-dir-ok = Директорія LibreFang: { $path }
doctor-check-librefang-dir-fail = Директорію LibreFang не знайдено.
doctor-check-librefang-dir-created = Створено директорію LibreFang
doctor-check-librefang-dir-create-fail = Не вдалося створити директорію
doctor-check-librefang-dir-not-found-init = Директорію LibreFang не знайдено. Спочатку запустіть `librefang init`.
doctor-check-env-ok = Файл .env (права доступу в нормі)
doctor-check-env-fixed = Файл .env (права доступу виправлено на 0600)
doctor-check-env-ok-generic = Файл .env
doctor-check-env-loose-warn = Файл .env має занадто відкриті права доступу ({ $mode }), має бути 0600
doctor-check-env-not-found-warn = Файл .env не знайдено (створіть за допомогою: librefang config set-key <provider>)
doctor-check-config-ok = Файл конфігурації: { $path }
doctor-check-config-syntax-fail = Файл конфігурації містить синтаксичні помилки: { $error }
doctor-check-config-not-found = Файл конфігурації не знайдено.
doctor-check-config-created = Створено config.toml за замовчуванням
doctor-check-config-create-fail = Не вдалося створити config.toml
doctor-check-cli-version = Версія CLI: { $version } (канал: { $channel })
doctor-check-update-available-warn = Доступне оновлення: { $current } -> { $latest } (див. https://github.com/librefang/librefang/releases)
doctor-check-cli-up-to-date = CLI оновлений до останньої версії
doctor-check-update-fail-warn = Не вдалося перевірити наявність оновлень (мережа недоступна)
doctor-check-daemon-running = Демон запущений за адресою { $url }
doctor-check-daemon-not-running-warn = Демон не запущений (запустіть за допомогою `librefang start`)
doctor-check-port-available = Порт { $address } вільний
doctor-check-port-in-use-warn = Порт { $address } використовується іншим процесом
doctor-check-stale-daemon-json-removed = Вилучено застарілий daemon.json
doctor-check-stale-daemon-json-warn = Знайдено застарілий daemon.json (демон не запущений). Запустіть з --repair для очищення.
doctor-check-db-ok = Файл бази даних (коректний SQLite)
doctor-check-db-invalid-fail = Файл бази даних існує, але не є коректним SQLite
doctor-check-db-not-found-warn = Файлу бази даних немає (буде створено при першому запуску)
doctor-check-disk-space-low-warn = Мало вільного місця на диску: доступно { $count }МБ
doctor-check-disk-space-ok = Вільне місце на диску: доступно { $count }МБ
doctor-check-manifests-ok = Маніфести агентів коректні
doctor-check-manifest-invalid-fail = Некоректний маніфест { $file }: { $error }
doctor-check-home-dir-fail = Не вдалося визначити домашню директорію
doctor-check-provider-key-rejected-warn = { $name } ({ $env_var }) - ключ відхилено (401/403)
doctor-check-endpoint-reachable = Ендпоінт { $name } доступний ({ $endpoint })
doctor-check-endpoint-unreachable-warn = Ендпоінт { $name } недоступний ({ $endpoint })
doctor-check-channel-token-format-warn = { $name } ({ $env_var }) - неочікуваний формат токена
doctor-check-config-env-missing-warn = Конфігурація посилається на { $env_var }, але його не встановлено в оточенні або у .env
doctor-check-config-deser-ok = Конфігурація успішно десеріалізується в KernelConfig
doctor-check-exec-policy = Політика виконання: mode={ $mode }, safe_bins={ $count }
doctor-check-include-file-ok = Підключений файл: { $path }
doctor-check-include-file-missing-warn = Підключений файл відсутній: { $path }
doctor-check-include-file-not-found-fail = Підключений файл не знайдено: { $path }
doctor-check-mcp-servers-count = Налаштовано серверів MCP: { $count }
doctor-check-mcp-empty-command-warn = Сервер MCP '{ $name }' має порожню команду
doctor-check-mcp-empty-url-warn = Сервер MCP '{ $name }' має порожню URL-адресу
doctor-check-mcp-empty-base-url-warn = Сервер MCP '{ $name }' має порожній base_url
doctor-check-mcp-no-compat-tools-warn = Сервер MCP '{ $name }' не має налаштованих інструментів http_compat
doctor-check-mcp-compat-header-empty-name-warn = Сервер MCP '{ $name }' має заголовок http_compat з порожнім ім'ям
doctor-check-mcp-compat-header-no-value-warn = Сервер MCP '{ $name }' має заголовок http_compat без value/value_env
doctor-check-mcp-compat-tool-empty-name-warn = Сервер MCP '{ $name }' має інструмент http_compat з порожнім ім'ям
doctor-check-mcp-compat-tool-empty-path-warn = Сервер MCP '{ $name }' має інструмент http_compat з порожнім шляхом
doctor-check-config-deser-fail = Помилка десеріалізації конфігурації в KernelConfig: { $error }
doctor-check-skills-loaded = Завантажено скілів: { $count }
doctor-check-skills-load-fail-warn = Не вдалося завантажити скіли: { $error }
doctor-check-skills-injection-ok = Усі скіли пройшли перевірку на ін'єкції промптів
doctor-check-mcp-catalog-templates = Шаблони каталогу MCP: { $templates }
doctor-check-mcp-configured-servers = Налаштовано серверів MCP: { $configured }
doctor-check-running-agents = Запущено агентів: { $count }
doctor-check-daemon-uptime = Час роботи демона: { $hours }год { $mins }хв
doctor-check-db-connectivity-ok = Підключення до бази даних: OK
doctor-check-db-status-fail = Стан бази даних: { $status }
doctor-check-health-detail-status-warn = Ендпоінт стану повернув { $status }
doctor-check-health-detail-fail-warn = Не вдалося запитати стан демона: { $error }
doctor-check-skills-loaded-daemon = Завантажено скілів у демоні: { $count }
doctor-check-rust-version = Rust: { $version }
doctor-check-rust-not-found-fail = Інструментарій Rust не знайдено
doctor-check-python-version = Python: { $version }
doctor-check-python-not-found-warn = Python не знайдено (необхідний для скілів на Python)
doctor-check-node-version = Node.js: { $version }
doctor-check-node-not-found-warn = Node.js не знайдено (необхідний для скілів на Node.js)
doctor-prompt-create-dir =     Створити зараз? [Y/n] 
doctor-prompt-create-config =     Створити конфігурацію за замовчуванням? [Y/n] 
doctor-section-providers =   LLM Провайдери:
doctor-section-connectivity = 

  Підключення до Мережі:
doctor-section-channels = 

  Інтеграція Каналів:
doctor-section-config-val = 

  Валідація Конфігурації:
doctor-section-skills = 

  Скіли:
doctor-check-skills-injection-warn = Попередження про ін'єкцію промпту в скілі: { $name }
doctor-section-mcp-servers =
  MCP-сервери:
doctor-section-daemon-health =
  Здоров'я демона:
doctor-check-daemon-mcp-status = MCP-сервери: { $configured } налаштовано, { $connected } підключено
doctor-check-daemon-mcp-health = Здоров'я MCP-серверів: { $healthy }/{ $total } здорових

doctor-suggest-groq = https://console.groq.com       (безкоштовно, швидко)
doctor-suggest-gemini = https://aistudio.google.com    (безкоштовний тариф)
doctor-suggest-deepseek = https://platform.deepseek.com  (дешево)

desktop-install-launched = Десктопний додаток запущено.
desktop-install-launch-fail = Не вдалося запустити { $path }: { $error }
desktop-install-launch-fail-generic = Не вдалося запустити десктопний додаток: { $error }
desktop-install-not-installed = LibreFang Desktop не встановлено.
desktop-install-prompt =   Завантажити та встановити зараз? [Y/n] 
desktop-install-skipped = Пропущено. Ви можете встановити його пізніше:
desktop-install-skipped-brew =   brew install --cask librefang   (macOS)
desktop-install-skipped-manual =   Або завантажте з https://github.com/librefang/librefang/releases
desktop-install-fetching = Отримання інформації про останній реліз...
desktop-install-unsupported = Непідтримувана платформа для автоматичного встановлення десктопної версії.
desktop-install-download-manual = Завантажте вручну: https://github.com/librefang/librefang/releases
desktop-install-github-fail = Не вдалося зв'язатися з GitHub: { $error }
desktop-install-parse-fail = Не вдалося розібрати інформацію про реліз: { $error }
desktop-install-kv-asset = Ресурс
desktop-install-downloading = Завантаження...
desktop-install-download-fail = Завантаження не вдалося: { $error }
desktop-install-download-complete = Завантаження завершено.
desktop-install-installing = Встановлення...
desktop-install-success = LibreFang Desktop успішно встановлено.
desktop-install-fail = Помилка встановлення: { $error }
desktop-install-running-installer = Запуск інсталятора...

doctor-audit-vault-key-unset = LIBREFANG_VAULT_KEY не встановлено — шифрування сховища вимкнено.
doctor-audit-vault-key-invalid-base64 = LIBREFANG_VAULT_KEY не є коректним base64: { $error }
doctor-audit-vault-key-invalid-base64-hint = Згенеруйте його за допомогою: openssl rand -base64 32
doctor-audit-vault-key-wrong-length = LIBREFANG_VAULT_KEY розкодовується в { $count } байтів; має бути рівно 32. Зверніть увагу, що 32 ASCII символи НЕ дорівнюють 32 байтам після декодування base64.
doctor-audit-vault-key-wrong-length-hint = Згенеруйте новий 32-байтний ключ: openssl rand -base64 32 (результат матиме 44 символи)
doctor-audit-vault-key-ok = LIBREFANG_VAULT_KEY успішно розкодовується в 32 байти.

doctor-audit-api-listen-no-config = config.toml не знайдено — пропуск перевірки api_listen.
doctor-audit-api-listen-invalid-toml = config.toml не є коректним TOML: { $error }
doctor-audit-api-listen-invalid-toml-hint = Відредагуйте ~/.librefang/config.toml або запустіть `librefang doctor --repair`.
doctor-audit-api-listen-unset = api_listen не встановлено в конфігурації — ядро використовуватиме значення за замовчуванням.
doctor-audit-api-listen-invalid-addr = api_listen `{ $address }` не є коректною сокет-адресою: { $error }
doctor-audit-api-listen-invalid-addr-hint = Використовуйте форму `хост:порт`, наприклад `127.0.0.1:4545` або `[::1]:4545`.
doctor-audit-api-listen-port-zero = api_listen `{ $address }` використовує порт 0 (тимчасовий, призначений ОС); клієнти не зможуть визначити URL-адресу демона після прив'язки.
doctor-audit-api-listen-port-zero-hint = Оберіть явний порт (за замовчуванням 4545), наприклад `127.0.0.1:4545`.
doctor-audit-api-listen-privileged = Порт api_listen { $port } є привілейованим (<1024); демон не зможе прив'язатися без прав root.
doctor-audit-api-listen-privileged-hint = Використовуйте порт >= 1024 (за замовчуванням 4545), якщо вам не потрібні права root навмисно.
doctor-audit-api-listen-ok = api_listen `{ $address }` успішно розібрано.

doctor-audit-config-not-found = { $path } не існує.
doctor-audit-config-not-found-hint = Запустіть `librefang init`, щоб створити конфігурацію за замовчуванням.
doctor-audit-config-read-fail = Не вдалося прочитати { $path }: { $error }
doctor-audit-config-ok = { $path } успішно розбирається як TOML.
doctor-audit-config-syntax-error = { $path } містить синтаксичні помилки TOML: { $error }
doctor-audit-config-syntax-error-hint = Відредагуйте { $path } або відновіть її з бекапу.

doctor-everyapi-absent = Шлюз EveryAPI не виявлено (немає CLI у PATH, немає файлу облікових даних) — підключати нічого.
doctor-everyapi-cli-not-logged-in = EveryAPI CLI є у PATH, але файл облікових даних не знайдено; спершу виконайте `everyapi login`, якщо хочете спрямувати LibreFang через цей шлюз.
doctor-everyapi-credentials-incomplete = Файл облікових даних EveryAPI існує, але не містить придатного relay_key; виконайте `everyapi login` ще раз, щоб оновити його.
doctor-everyapi-not-connected = Облікові дані EveryAPI знайдено; LibreFang автоматично виявить керованого провайдера й використає поточний relay key без копіювання.
doctor-everyapi-provider-only = Запис провайдера EveryAPI активний у { $path }; API-драйвери йдуть через шлюз.
doctor-everyapi-provider-without-credentials = Запис провайдера EveryAPI існує у { $path }, але придатного relay-ключа не знайдено; запити через шлюз не пройдуть автентифікацію.
doctor-everyapi-provider-without-credentials-hint = Виконайте `everyapi login`, потім `librefang models connect everyapi`, щоб оновити збережений ключ.
doctor-everyapi-env-route-only = Змінна середовища { $var } спрямовує драйвери-підпроцеси CLI (claude-code, codex-cli) на { $host }; у LibreFang немає відповідного запису провайдера, тож API-драйвери й далі використовують налаштованих провайдерів.
doctor-everyapi-both-routes = Одночасно активні два незалежні маршрути до шлюзу: { $var } спрямовує драйвери-підпроцеси CLI (claude-code, codex-cli) на { $host }, а запис провайдера у { $path } окремо маршрутизує API-драйвери. Який саме маршрут діє для конкретного агента, залежить від його драйвера, а не від жодного з цих налаштувань.
doctor-everyapi-both-routes-hint = Залиште обидва лише якщо ви свідомо покриваєте CLI- та API-драйвери окремо; інакше приберіть { $var } або видаліть { $path }, щоб діяв один маршрут.

# `librefang models connect everyapi`
everyapi-connect-title = Підключення шлюзу EveryAPI
everyapi-connect-unknown-target = Невідомий шлюз '{ $target }'.
everyapi-connect-unknown-target-fix = Наразі підтримується єдина ціль: `librefang models connect everyapi`.
everyapi-connect-credentials-missing = Не вдалося визначити, де EveryAPI зберігає облікові дані.
everyapi-connect-credentials-missing-fix = Спершу виконайте `everyapi login`, потім запустіть цю команду ще раз.
everyapi-connect-credentials-unreadable = Не вдалося прочитати файл облікових даних EveryAPI за шляхом { $path }.
everyapi-connect-credentials-malformed = Файл облікових даних EveryAPI за шляхом { $path } не є коректним JSON.
everyapi-connect-credentials-no-api-base = Файл облікових даних EveryAPI за шляхом { $path } не містить api_base.
everyapi-connect-credentials-no-relay-key = Файл облікових даних EveryAPI за шляхом { $path } не містить relay_key.
everyapi-connect-models-fetch-failed = Не вдалося отримати список моделей шлюзу; провайдер буде зареєстровано без моделей.
everyapi-connect-models-fetch-failed-fix = Переконайтеся, що шлюз доступний, і запустіть команду ще раз, щоб заповнити список моделей.
everyapi-connect-models-fetch-unauthorized = Шлюз відхилив relay-ключ, тому нічого не записано.
everyapi-connect-models-fetch-unauthorized-fix = Виконайте `everyapi login`, щоб оновити ключ, потім повторіть цю команду.
everyapi-connect-models-fetch-failed-would-clobber = Не вдалося отримати список моделей шлюзу, а наявний запис провайдера вже містить моделі; відмова замінювати його порожнім.
everyapi-connect-provider-rejected = Демон відхилив визначення провайдера: { $error }
everyapi-connect-pricing-fetch-failed = Не вдалося отримати тарифи шлюзу; моделі буде зареєстровано без потокенної ціни.
everyapi-connect-pricing-fetch-failed-fix = Переконайтеся, що шлюз доступний, і запустіть команду ще раз, щоб заповнити тарифи. До того часу витрати на ці моделі не враховуються в жодному бюджеті.
everyapi-connect-serialize-failed = Не вдалося побудувати каталог провайдера: { $error }
everyapi-connect-key-saved = Relay-ключ збережено у файлі .env LibreFang під іменем { $env_var }.
everyapi-connect-key-save-failed = Не вдалося зберегти relay-ключ: { $error }
everyapi-connect-provider-written-daemon = Провайдера зареєстровано через запущений демон у { $path }; перезапуск не потрібен.
everyapi-connect-provider-written-file = Провайдера записано до { $path }.
everyapi-connect-provider-write-failed = Не вдалося записати файл провайдера: { $error }
everyapi-connect-restart-required = Перезапустіть демон, щоб він підхопив нового провайдера.
everyapi-connect-models-registered = Зареєстровано моделей: { $count }.
everyapi-connect-models-skipped = Пропущено моделей: { $count }.
everyapi-connect-skip-no-metadata = { $model }: для цієї моделі невідомі ані контекстне вікно, ані ліміт виводу, а текстова модель без обох цих значень відкидається під час завантаження каталогу.
everyapi-connect-skip-no-context-window = { $model }: для цієї моделі відомий ліміт виводу, але невідоме контекстне вікно, а текстова модель без обох цих значень відкидається під час завантаження каталогу.
everyapi-connect-skip-no-output-limit = { $model }: для цієї моделі відоме контекстне вікно, але невідомий ліміт виводу, а текстова модель без обох цих значень відкидається під час завантаження каталогу.
everyapi-connect-token-limits-borrowed = Шлюз не публікує контекстного вікна та/або ліміту виводу для цих моделей, тому відсутнє значення запозичено з вбудованого знімка OpenRouter — воно описує ту копію моделі, а не цей шлюз: { $models }
everyapi-connect-models-unpriced = Ці моделі не мають потокенної ціни — їх немає в тарифах шлюзу або вони тарифікуються за виклик — тому їхні витрати записуються як невідомі, а не як безкоштовні: { $models }
everyapi-connect-streaming-only = Ці моделі приймають лише потокові запити й завершаться помилкою на будь-якому непотоковому виклику (ущільнення контексту, проактивна пам'ять, майстерня навичок, веб-доповнення): { $models }
everyapi-connect-default-hint = Запустіть ще раз із --set-default, щоб зробити { $model } типовою моделлю демона.
everyapi-connect-default-set = Типову модель встановлено на { $model }.
everyapi-connect-default-failed = Не вдалося зробити { $model } типовою моделлю (HTTP { $status }).
everyapi-connect-default-needs-daemon = Демон не запущено, тому модель за замовчуванням не змінено. Запустіть його та повторіть `librefang models connect everyapi --set-default`.
everyapi-connect-default-url-pin-failed = Не вдалося закріпити URL шлюзу в config.toml; модель за замовчуванням встановлено, але перезапущений демон може її не розв'язати.
everyapi-connect-default-no-candidate = Жодної текстової моделі не зареєстровано, тому немає що робити типовою моделлю.

doctor-audit-desktop-deps-no-pkg-config = pkg-config не знайдено — неможливо перевірити стек GTK/WebKit, потрібний застосунку для стільниці. Для встановлення лише CLI він не потрібен.
doctor-audit-desktop-deps-ok = Стек GTK/WebKit для стільниці наявний — pkg-config знаходить { $module }.
doctor-audit-desktop-deps-webkit-missing = pkg-config знаходить { $gtk }, але не WebKitGTK ({ $webkit }); застосунок для стільниці не зможе відмалювати вікно.
doctor-audit-desktop-deps-stack-missing = Стек GTK/WebKit для стільниці не знайдено — застосунку для стільниці потрібні { $modules }, самому CLI — ні.
doctor-audit-desktop-deps-distro-unknown = цей дистрибутив Linux
doctor-audit-desktop-deps-hint-apt = У { $distro } знайдіть пакунки, що надають { $modules }, за допомогою `apt-cache search webkit2gtk`, а потім встановіть їх через `sudo apt install <package>`. Назви пакунків різняться між випусками, тому шукайте, а не вгадуйте.
doctor-audit-desktop-deps-hint-pacman = У { $distro } знайдіть пакунки, що надають { $modules }, за допомогою `pacman -Ss webkit2gtk`, а потім встановіть їх через `sudo pacman -S <package>`. Назви пакунків різняться між випусками, тому шукайте, а не вгадуйте.
doctor-audit-desktop-deps-hint-dnf = У { $distro } знайдіть пакунки, що надають { $modules }, за допомогою `dnf search webkit2gtk`, а потім встановіть їх через `sudo dnf install <package>`. Назви пакунків різняться між випусками, тому шукайте, а не вгадуйте.
doctor-audit-desktop-deps-hint-nix = У { $distro } імперативне встановлення бібліотек розробки не працює — скористайтеся devShell з flake або пакунком librefang-desktop замість того, щоб встановлювати { $modules } вручну.
doctor-audit-desktop-deps-hint-generic = У { $distro } встановіть пакунки розробки GTK 3 та WebKitGTK, які надає ваш менеджер пакунків, доки pkg-config не почне знаходити { $modules }.

# launcher menu items
launcher-menu-get-started = Налаштувати та запустити
launcher-menu-get-started-hint = Провайдери, API-ключі, моделі, міграція
launcher-menu-settings = Налаштування
launcher-menu-settings-hint = Провайдери, API-ключі, моделі, воркфлоу
launcher-menu-chat = Чат з агентом
launcher-menu-chat-hint = Швидкий чат у терміналі
launcher-menu-dashboard = Відкрити панель приладів
launcher-menu-dashboard-hint = Запустити веб-інтерфейс у браузері
launcher-menu-desktop = Відкрити десктопний додаток
launcher-menu-desktop-hint = Запустити нативний десктопний додаток
launcher-menu-tui = Запустити термінальний UI
launcher-menu-tui-hint = Інтерактивна консольна панель керування
launcher-menu-help = Показати всі команди
launcher-menu-help-hint = Вивести повну довідку --help

# launcher screen strings
launcher-welcome = Ласкаво просимо! Давайте налаштуємо систему.
launcher-checking-daemon = Перевірка стану демона…
launcher-daemon-running = Демон запущений за адресою { $url }
launcher-daemon-agents = { $count ->
    [one]  ({ $count } агент)
    [few]  ({ $count } агенти)
   *[other]  ({ $count } агентів)
}
launcher-daemon-no-running = Демон не запущений
launcher-provider = Провайдер: { $provider }
launcher-no-keys = API-ключі не виявлено
launcher-hint-re-run =   Запустіть 'Налаштування' для вибору провайдера
launcher-hint-get-started =   Оберіть 'Налаштувати та запустити' для конфігурації
launcher-migration-question = Переходите з { $source }? 
launcher-migration-hint = 'Налаштувати та запустити' включає автоматичну міграцію.
launcher-menu-hints = ↑↓/jk навігація  1-9 швидкий вибір  enter підтвердити  q вихід
launcher-help-title = Усі команди
launcher-help-subtitle =   — q/Esc для повернення
launcher-help-hints = ↑↓/jk прокрутка  PgUp/PgDn  g/G вгору/вниз  q назад

# CLI shared UI strings
common-warning-config-default = попередження: { $error }; використовуються стандартні значення конфігурації для цієї команди
ui-brand-tagline = Відкрита операційна система для агентів
ui-brand-title = LibreFang Agent OS
ui-label-hint = підказка:
ui-label-next-steps = Наступні кроки
ui-label-fix = виправити:
ui-label-try = спробувати:
ui-provider-not-set = { $env_var } не налаштовано
progress-fail = [ПОМИЛКА]

# Table headers / Shared labels
label-header-name = НАЗВА
label-header-kind = ТИП
label-header-configured = НАЛАШТОВАНО
label-header-token = ТОКЕН
label-header-alias = АЛІАС
label-header-provider = ПРОВАЙДЕР
label-header-id = ID
label-header-agent = АГЕНТ
label-header-category = КАТЕГОРІЯ
label-header-description = ОПИС
label-header-hand = HAND
label-header-instance = ІНСТАНС
label-header-model = МОДЕЛЬ
label-header-status = СТАТУС
label-header-type = ТИП
label-header-timestamp = ЧАС
label-header-event = ПОДІЯ
label-header-key = КЛЮЧ
label-header-value = ЗНАЧЕННЯ
label-header-enabled = УВІМКНЕНО
label-header-url = URL

# Channel command specific keys
# Scoped by channel TYPE, not by sidecar instance — usage_events.channel stores the type, so every bot of the same type shares the count (#6606).
channel-header-msgs-24h-by-type = ПОВІДОМЛЕНЬ ЗА 24 ГОД (ЗА ТИПОМ)
channel-header-connected = ПІДКЛЮЧЕНО
channel-header-in-out = ВХІД/ВИХІД
channel-liveness-not-started = НЕ ЗАПУЩЕНО
channel-last-errors-heading = Остання зафіксована помилка кожного каналу (залипає — записується при збої й не очищується після відновлення):
channel-last-error-entry = { $name }: { $error }
channel-error-save-failed-no-body = збереження відхилено (тіло помилки відсутнє)

# Models command specific keys
model-none-in-catalog = У каталозі немає моделей.
model-header-model = МОДЕЛЬ
model-header-tier = ТІР
model-header-context = КОНТЕКСТ
model-header-resolves-to = ВКАЗУЄ НА
model-header-auth = АВТОРИЗАЦІЯ
model-header-models = МОДЕЛІ
model-header-base-url = БАЗОВИЙ URL
model-overrides-cleared = Перевизначення для моделі { $model } очищено.
model-overrides-clear-failed = Не вдалося очистити перевизначення для { $model }: { $status }
model-overrides-header-field = ПОЛЕ
model-overrides-header-value = ЗНАЧЕННЯ
model-overrides-none-set = Для моделі { $model } не встановлено перевизначень.
model-overrides-saved = Перевизначення для моделі { $model } збережено.
model-overrides-save-failed = Не вдалося зберегти перевизначення для { $model }: { $status }
model-picker-item =     { $idx }. { $id } { $tier }

# Approvals command specific keys
approval-none-pending = Немає апрувів у черзі.
approval-header-status = СТАТУС
approval-header-request = ЗАПИТ

# Auth command specific keys
auth-error-create-home-dir = Не вдалося створити домашню директорію LibreFang: { $error }
auth-error-write-secrets = Не вдалося записати secrets.env: { $error }
auth-error-parse-config = Не вдалося розібрати config.toml: { $error }
auth-error-default-model-not-table = default_model не є таблицею
auth-error-write-config = Не вдалося записати config.toml: { $error }
auth-pool-add-hint = Додайте його за допомогою:
auth-pool-add-example =   librefang auth pool add openai OPENAI_API_KEY_1 --label Primary --priority 10
auth-pool-header = { $provider }  ({ $strategy })
auth-pool-keys-available =   доступно ключів: { $available }/{ $total }
auth-pool-cooldown-left = (залишилось { $secs }с)
auth-pool-status-invalid = некоректний
auth-pool-status-exhausted = вичерпаний
auth-pool-status-cooldown = охолодження
auth-pool-status-env-missing = відсутня змінна оточення
auth-pool-status-healthy = здоровий
auth-pool-key-requests = запитів={ $count }
auth-pool-key-item =     - [{ $label }] { $key_display }  priority={ $pri }{ $reqs_str }  status={ $status }
auth-hash-add-config-hint = Додайте до config.toml:
auth-hash-config-entry =   dashboard_pass_hash = "{ $hash }"
auth-enter-api-key-prompt = Введіть ключ API:
auth-api-key-empty = Ключ API не може бути порожнім.
auth-api-key-generated = Новий ключ API (передайте його своїм клієнтам — він показується лише один раз):
auth-api-key-config-entry =   api_key_hash = "{ $hash }"
auth-api-key-remove-plaintext-hint = Потім видаліть рядок `api_key` із відкритим текстом. Клієнти й далі надсилають сам ключ; змінюється лише копія, яку зберігає демон.
auth-api-key-cli-driver-caveat = Виняток: якщо ви використовуєте драйвер на основі CLI (claude-code), залиште копію, яку можна надіслати — `api_key = "vault:NAME"` або змінну LIBREFANG_API_KEY. Такі драйвери звертаються до власної точки /mcp демона, а хеш не можна надіслати як bearer-токен, тож без жодного з них кожен виклик інструмента отримує 401.

# Agent command specific keys
agent-spawn-id-label =   ID:   { $id }
agent-spawn-name-label =   Ім'я: { $name }
error-unknown = Невідома помилка
label-unknown = <невідомо>
label-header-state = СТАТУС
label-header-created = СТВОРЕНО
label-header-msgs = ПОВІД.
label-header-last-active = ВОСТАННЄ АКТИВНИЙ
label-session-state-running = активна
label-session-state-idle = очікування

# Daemon command specific keys
daemon-error-resolve-exe = визначення поточного виконуваного файлу: { $error }
daemon-error-create-log-dir = створення директорії логів { $path }: { $error }
daemon-error-open-log = відкриття логу демона { $path }: { $error }
daemon-error-clone-log-handle = клонування дескриптора логу демона { $path }: { $error }
daemon-error-spawn-detached = запуск фонового процесу демона: { $error }
daemon-error-failed-create-log-dir = Не вдалося створити директорію логів { $path }: { $error }
daemon-error-failed-open-log = Не вдалося відкрити файл логу демона { $path }: { $error }

# --- Skill commands ---
skill-name-empty = назва скіла порожня
skill-name-unsafe = небезпечна назва скіла '{ $name }': повинна бути одним компонентом шляху (без '/', '\', '..' або абсолютного шляху)
skill-hand-not-found = Hand '{ $hand }' не знайдено у { $path }
skill-openclaw-detected = Виявлено формат скіла OpenClaw. Конвертація...
skill-install-refused = Відмова у встановленні скіла: { $error }
skill-write-manifest-failed = Не вдалося записати маніфест: { $error }
skill-openclaw-installed-to-hand = Встановлено OpenClaw скіл '{ $name }' до hand '{ $hand }'
skill-openclaw-installed = Встановлено OpenClaw скіл: { $name }
skill-openclaw-convert-failed = Не вдалося конвертувати OpenClaw скіл: { $error }
skill-no-toml = Не знайдено skill.toml у { $path }
skill-read-toml-failed = Помилка читання skill.toml: { $error }
skill-parse-toml-failed = Помилка парсингу skill.toml: { $error }
skill-installed-to-hand = Встановлено скіл '{ $name }' v{ $version } до hand '{ $hand }'
skill-installed = Встановлено скіл: { $name } v{ $version }
skill-installed-hub-to-hand = Встановлено { $source } { $version } до hand '{ $hand }'
skill-installed-hub = Встановлено { $source } { $version }
skill-install-failed = Не вдалося встановити скіл: { $error }
skill-list-none-hand = Немає встановлених скілів для hand '{ $hand }'.
skill-list-none = Немає встановлених скілів.
skill-list-count-hand = Встановлено скілів ({ $count }) для hand '{ $hand }':
skill-list-count = Встановлено скілів ({ $count }):
skill-list-load-failed = Помилка завантаження скілів: { $error }
skill-removed-from-hand = Видалено скіл '{ $name }' з hand '{ $hand }'
skill-removed = Видалено скіл: { $name }
skill-remove-failed = Не вдалося видалити скіл: { $error }
skill-search-none = Не знайдено скілів за запитом "{ $query }".
skill-search-results-header = Знайдено скіли за запитом "{ $query }":
skill-search-install-hint = встановити: librefang skill install { $id }
skill-search-failed = Помилка пошуку: { $error }
skill-validation-failed = Помилка валідації скіла: { $error }
skill-execution-failed = Помилка виконання скіла: { $error }
skill-package-failed = Не вдалося упакувати скіл: { $error }
skill-determine-dir-failed = Не вдалося визначити поточну директорію: { $error }
skill-unsupported-runtime = Непідтримуване середовище виконання '{ $runtime }'. Оберіть одне з: python, node, wasm.
skill-create-dir-failed = Помилка створення директорії скіла: { $error }
skill-create-exists = Скіл уже існує за шляхом { $path }. Оберіть іншу назву або спершу видаліть його.
skill-create-write-failed = Помилка запису { $path }: { $error }
skill-create-name-invalid = Неприпустима назва скіла '{ $name }': використовуйте лише літери, цифри, '-' і '_'.
skill-registry-load-failed = Помилка завантаження реєстру скілів: { $error }
skill-not-found = Скіл '{ $name }' не знайдено у { $path }
skill-read-file-failed = Не вдалося прочитати { $path }: { $error }
skill-create-skills-dir-failed = Не вдалося створити директорію скілів: { $error }
skill-create-failed = Помилка створення: { $error }
skill-update-failed = Помилка оновлення: { $error }
skill-patch-failed = Помилка накладання патчу: { $error }
skill-delete-failed = Помилка видалення: { $error }
skill-rollback-failed = Помилка відкату змін: { $error }
skill-write-file-failed = Помилка запису файлу: { $error }
skill-remove-file-failed = Помилка видалення файлу: { $error }
skill-serialize-history-failed = Не вдалося серіалізувати історію: { $error }
skill-read-pending-failed = Не вдалося прочитати директорію очікуваних скілів: { $error }
skill-load-candidate-failed = Не вдалося завантажити кандидата: { $error }
skill-render-candidate-failed = Не вдалося згенерувати кандидата як TOML: { $error }
skill-approve-candidate-failed = Помилка апруву: { $error }
skill-reject-candidate-failed = Помилка відхилення: { $error }
skill-publish-failed = Помилка публікації: { $error }
skill-marketplace-config-invalid = Некоректний розділ [skills.promotion] у config.toml: { $error }
skill-evolution-label = Скіл: { $name }
skill-version-label = Поточна версія: { $version }
skill-use-count-label = Кількість використання: { $count }
skill-evolution-count-label = Кількість еволюцій: { $count }
skill-no-history = Історію версій не записано.
skill-no-pending = Немає очікуваних кандидатів скілів.{ $filter }
skill-pending-filter =  (фільтр: агент { $agent })
skill-approved-candidate = Апрувнуто кандидата { $id } → встановлено скіл '{ $name }' (v{ $version }).
skill-rejected-candidate = Відхилено та видалено кандидата { $id }.
skill-validated = Валідовано скіл: { $name } v{ $version }
skill-validated-runtime =   Середовище: { $runtime }
skill-validated-source =   Джерело: { $path }
skill-validated-description =   Опис: { $description }
skill-validated-tools =   Тули: { $tools }
skill-refusing-warnings = Відмова у виконанні скіла з критичними попередженнями валідації.
skill-validated-only = Тільки валідація: не оголошено тулу для виконання.
skill-invalid-input-json = Некоректний --input JSON: { $error }
skill-tool-result-header = Результат тули ({ $name }):
skill-validation-complete = Валідацію завершено.
skill-execution-skipped = Виконання пропущено: { $message }
skill-preparing = Підготовка скіла: { $name } v{ $version }
skill-refusing-publish = Відмова в публікації скіла з критичними попередженнями валідації.
skill-bundle-created = Архів створено: { $path }
skill-bundle-sha =   SHA256: { $sha }
skill-bundle-size =   Розмір: { $size } байт
skill-dry-run = Тільки сухий запуск (dry run).
skill-dry-run-repo =   Репозиторій: { $repo }
skill-dry-run-tag =   Тег: { $tag }
skill-github-token-required = Токен GitHub не знайдено. Встановіть GITHUB_TOKEN або GH_TOKEN, або збережіть його у сховищі командою `librefang vault set GITHUB_TOKEN`, або перезапустіть з параметром --dry-run.
skill-publishing-progress = Публікація { $name }@{ $tag }
skill-publish-success = Опубліковано { $name } в { $repo }@{ $tag }
skill-publish-release-url = Реліз: { $url }
skill-warnings-none =   Попередження: немає
skill-warnings-header =   Попередження:
skill-prompt-name = Назва скіла: 
skill-prompt-description = Опис: 
skill-prompt-runtime = Середовище (python/node/wasm) [python]: 
skill-created = Скіл створено: { $path }
skill-created-files-header = Файли:
skill-created-next-steps-header = Наступні кроки:
skill-created-step-edit =   { $step }. Відредагуйте точку входу для реалізації логіки скіла
skill-created-step-test =   { $step }. Протестуйте локально: librefang skill test { $path }
skill-created-step-install =   { $step }. Встановіть: librefang skill install { $path }

# --- Monitoring & Status ---
monitoring-no-audit = Немає записів аудиту безпеки.
monitoring-no-memory = Немає записів пам'яті для агента '{ $agent }'.
monitoring-no-devices = Немає підключених пристроїв.
monitoring-no-webhooks = Вебхуки не налаштовані.
label-last-seen = ВОСТАННЄ БАЧИЛИ
status-watch-header =   { $status } (оновлення кожні { $interval }с, Ctrl+C для виходу)
status-warning-config = попередження: { $error }; використовуються стандартні значення конфігурації для показу статусу
status-summary-up = librefang { $version } { $state } час роботи={ $uptime } { $auth } ({ $base })
status-peers-connected = { $connected } підключено / { $total } відомо
status-agents-active = { $active } запущено / { $total } всього
status-mb = { $mb } МБ
status-summary-down = librefang зупинено home={ $home } default={ $provider }/{ $model }
status-uptime-format = { $hours }год { $mins }хв
# --- Brand/proper names ---
brand-openai = OpenAI
brand-openrouter = OpenRouter
brand-deepseek = DeepSeek
brand-deepinfra = DeepInfra
brand-byteplus = BytePlus
brand-azure-openai = Azure OpenAI
brand-github-copilot = GitHub Copilot
brand-huggingface = Hugging Face
brand-openai-codex = OpenAI Codex
brand-claude-code = Claude Code
brand-vertex-ai = Vertex AI
brand-nvidia-nim = NVIDIA NIM
brand-zai = Z.ai
brand-kimi-coding = Kimi Coding
brand-alibaba-coding-plan = Alibaba Coding Plan
brand-slack-app = Slack App
brand-slack-bot = Slack Bot
brand-telegram = Telegram
brand-discord = Discord
brand-openclaw-openfang = OpenClaw / OpenFang
brand-openclaw = OpenClaw
brand-openfang = OpenFang

# --- Number/unit formatting templates ---
format-bytes-gib = { $value } ГіБ
format-bytes-mib = { $value } МіБ
format-bytes-kib = { $value } КіБ
format-bytes-b = { $value } Б
format-size-mb = ({ $value } МБ)

format-uptime-s = { $secs }с
format-uptime-ms = { $mins }хв { $secs }с
format-uptime-hm = { $hours }г { $mins }хв
format-uptime-hms = { $hours }г { $mins }хв { $secs }с
format-uptime-dh = { $days }д { $hours }г
format-uptime-dhm = { $days }д { $hours }г { $mins }хв

# --- Desktop install & Update errors ---
desktop-install-unsupported-platform = Непідтримувана платформа
desktop-install-error-hdiutil-attach = Помилка підключення hdiutil attach: { $error }
desktop-install-error-app-not-found = LibreFang.app не знайдено в DMG
desktop-install-error-remove-old = Не вдалося видалити попередню інсталяцію: { $error }
desktop-install-error-cp = Помилка виконання cp: { $error }
desktop-install-error-copy-applications = Помилка копіювання до /Applications: { $error }
desktop-install-error-run-installer = Не вдалося запустити інсталятор: { $error }
desktop-install-error-installer-status = Інсталятор завершив роботу з помилкою: { $status }
desktop-install-error-localappdata = Не вдалося визначити %LOCALAPPDATA%
desktop-install-error-binary-not-found = Інсталятор завершив роботу, але бінарний файл не знайдено за очікуваним шляхом
desktop-install-error-home-dir = Не вдалося визначити домашню директорію
desktop-install-error-create-dir = Не вдалося створити { $path }: { $error }
desktop-install-error-copy-appimage = Не вдалося скопіювати AppImage: { $error }
desktop-install-error-http = HTTP-запит завершився помилкою: { $error }
desktop-install-error-create = Не вдалося створити { $path }: { $error }
desktop-install-error-write = Помилка запису: { $error }
desktop-install-error-too-large = завантажений інсталятор перевищує ліміт безпеки { $limit } МіБ (спостережено щонайменше { $bytes } байт); перервано
desktop-install-gatekeeper-notice = macOS може попросити підтвердити відкриття LibreFang під час першого запуску; це Gatekeeper перевіряє нотаризацію застосунку.

maintenance-error-github-request = GitHub-запит завершився помилкою: { $error }
maintenance-error-github-status = GitHub API повернув статус { $status }
maintenance-error-decode-release = Не вдалося декодувати метадані релізу: { $error }
maintenance-error-missing-tag = У метаданих релізу відсутній `tag_name`
maintenance-error-decode-list = Не вдалося декодувати список релізів: { $error }
maintenance-error-no-release = Не знайдено відповідного релізу для каналу '{ $channel }'
maintenance-error-http-client = Не вдалося створити HTTP-клієнт: { $error }
maintenance-error-powershell-updater = Не вдалося запустити оновлення через PowerShell: { $error }
maintenance-error-run-installer = Не вдалося запустити інсталятор: { $error }
maintenance-error-installer-status = Інсталятор завершив роботу зі статусом { $status }
maintenance-error-download-fail = Помилка завантаження: { $error }
maintenance-error-download-status = Завантаження повернуло статус { $status }
maintenance-error-read-response = Не вдалося прочитати тіло відповіді: { $error }
maintenance-error-create-dir = Не вдалося створити директорію оновлень: { $error }
maintenance-error-create-script = Не вдалося створити скрипт оновлення: { $error }
maintenance-error-write-script = Не вдалося записати скрипт оновлення: { $error }

common-error-find-exe = Не вдалося знайти виконуваний файл: { $error }
common-error-spawn-daemon = Не вдалося запустити демон: { $error }
common-error-daemon-timeout = Демон не став готовим протягом 10 секунд

# tui/chat_runner.rs
chat-runner-owner-notice = [owner_notice] { $preview }
chat-runner-error-prefix = Помилка: { $error }
chat-runner-no-active-connection = Немає активного з'єднання
chat-runner-unknown-command = Невідома команда: { $command }. Введіть /help
chat-runner-status-mode-daemon = Режим: демон ({ $url })
chat-runner-status-agent = Агент: { $name }
chat-runner-status-mode-inprocess = Режим: вбудоване ядро
chat-runner-status-agents-count = Агенти: { $count }
chat-runner-status-mode-disconnected = Режим: відключено
chat-runner-chat-history-cleared = Історію чату очищено.
chat-runner-session-reset = Сесію скинуто — починаємо заново.
chat-runner-session-reset-failed = Не вдалося скинути сесію.
chat-runner-thinking-set = Рівень міркування встановлено на { $level } для цієї сесії.
chat-runner-thinking-cleared = Рівень міркування скинуто — застосовується стандартний рівень агента.
chat-runner-thinking-invalid = Невідомий аргумент '{ $argument }'. { $usage }
chat-runner-thinking-failed = Не вдалося встановити рівень міркування: { $error }
chat-runner-thinking-no-session = Не вдалося знайти сесію цього чату на демоні.
chat-runner-agent-killed = Агента "{ $name }" примусово зупинено.
chat-runner-failed-kill-agent = Не вдалося примусово зупинити агента "{ $name }".
chat-runner-kill-failed = Не вдалося примусово зупинити: { $error }
chat-runner-no-backend-connected = Не підключено до бекенду.
chat-runner-goal-daemon-unsupported = /goal ще не підтримується під час підключення до демона — створіть і запустіть ціль з панелі приладів.
chat-runner-no-models-available = Немає доступних моделей.
chat-runner-switched-model = Переключено на { $model }
chat-runner-failed-switch-model = Не вдалося переключитися на { $model }
chat-runner-switch-failed = Помилка перемикання: { $error }
chat-runner-welcome-help-hint = /help для довідки • /exit для виходу
chat-runner-spawning-agent = Запуск агента '{ $name }'…
chat-runner-no-agent-templates = Шаблонів агентів не знайдено. Запустіть `librefang init`.
chat-runner-invalid-template = Некоректний шаблон '{ $name }': { $error }
chat-runner-spawn-failed = Не вдалося запустити: { $error }
chat-runner-booting-kernel = Завантаження ядра…
chat-runner-booting-kernel-hint =   Це може зайняти деякий час, поки ядро ініціалізується.
chat-runner-failed-start = Не вдалося запустити
chat-runner-press-esc-to-exit =   Натисніть Esc для виходу.

# tui/event.rs
tui-event-workflow-completed = Воркфлоу завершено
tui-event-workflow-still-running = Воркфлоу запущено; ще виконується (запуск { $id })
tui-event-workflow-run-failed = Запуск воркфлоу не вдався ({ $status }): { $detail }
tui-event-workflow-exec-not-available-in-process = Виконання воркфлоу недоступне в інпроцес-режимі
tui-event-workflow-create-not-available-in-process = Створення воркфлоу недоступне в інпроцес-режимі
tui-event-workflow-steps-empty = Потрібні кроки: введіть JSON-масив об'єктів кроків
tui-event-workflow-steps-invalid = Кроки не є коректним JSON: { $error }
tui-event-workflow-steps-not-array = Кроки мають бути JSON-масивом об'єктів кроків
tui-event-workflow-create-failed = Не вдалося створити воркфлоу ({ $status }): { $detail }
tui-event-trigger-create-not-available-in-process = Створення тригерів недоступне в інпроцес-режимі
tui-event-trigger-delete-failed = Не вдалося видалити тригер { $trigger_id }
tui-event-trigger-delete-not-available-in-process = Видалення тригерів недоступне в інпроцес-режимі
tui-event-agent-kill-failed = Не вдалося примусово зупинити агента { $agent_id }
tui-event-agent-invalid-id = Недійсний ID агента: { $agent_id }
tui-event-skills-fetch-failed = Не вдалося отримати скіли
tui-event-mcp-fetch-failed = Не вдалося отримати MCP-сервери
tui-event-channels-fetch-failed = Не вдалося отримати канали
tui-event-skills-update-failed = Не вдалося оновити скіли
tui-event-skills-update-error = Оновлення скілів: { $error }
tui-event-mcp-update-failed = Не вдалося оновити MCP-сервери
tui-event-channels-update-failed = Не вдалося оновити канали
tui-event-mcp-update-error = Оновлення MCP: { $error }
tui-event-channels-update-error = Оновлення каналів: { $error }
tui-event-session-delete-failed = Не вдалося видалити сесію { $session_id }
tui-event-session-management-not-available-in-process = Управління сесіями недоступне в інпроцес-режимі
tui-event-promote-missing-pr-url = Відсутній URL PR у відповіді
tui-event-promote-http-error = { $status }: { $detail }
tui-event-promote-not-available-in-process = Просування доступне лише при підключенні до демона
tui-event-kv-save-failed = Не вдалося зберегти пару ключ-значення
tui-event-kv-not-available-in-process = Memory KV недоступне в інпроцес-режимі
tui-event-kv-delete-failed = Не вдалося видалити пару ключ-значення
tui-event-daemon-http-status = HTTP { $status }
tui-event-daemon-failure-detail = { $summary }: { $detail }
tui-event-dashboard-status-fetch-failed = Не вдалося завантажити стан демона
tui-event-dashboard-audit-fetch-failed = Не вдалося завантажити останню активність
tui-event-workflows-fetch-failed = Не вдалося завантажити робочі процеси
tui-event-triggers-fetch-failed = Не вдалося завантажити тригери
tui-event-sessions-fetch-failed = Не вдалося завантажити сесії
tui-event-agents-fetch-failed = Не вдалося завантажити агентів
tui-event-kv-fetch-failed = Не вдалося завантажити пам'ять агента { $agent_id }
tui-event-clawhub-search-failed = Пошук у ClawHub не вдався
tui-event-clawhub-browse-failed = Не вдалося переглянути ClawHub
tui-event-templates-fetch-failed = Не вдалося завантажити шаблони агентів
tui-event-providers-fetch-failed = Не вдалося завантажити провайдерів
tui-event-security-fetch-failed = Не вдалося завантажити стан безпеки
tui-event-audit-fetch-failed = Не вдалося завантажити журнал аудиту
tui-event-usage-summary-fetch-failed = Не вдалося завантажити зведення використання
tui-event-usage-by-model-fetch-failed = Не вдалося завантажити використання за моделями
tui-event-usage-by-agent-fetch-failed = Не вдалося завантажити використання за агентами
tui-event-tools-fetch-failed = Не вдалося завантажити інструменти
tui-event-groups-fetch-failed = Не вдалося завантажити групи
tui-event-peers-fetch-failed = Не вдалося завантажити пірів
tui-event-logs-fetch-failed = Не вдалося завантажити журнали
tui-event-goals-fetch-failed = Не вдалося завантажити цілі
tui-event-hands-fetch-failed = Не вдалося завантажити Hands
tui-event-active-hands-fetch-failed = Не вдалося завантажити активні Hands
tui-event-extensions-fetch-failed = Не вдалося завантажити розширення
tui-event-extension-health-fetch-failed = Не вдалося завантажити стан розширень
tui-event-comms-topology-fetch-failed = Не вдалося завантажити топологію агентів
tui-event-comms-events-fetch-failed = Не вдалося завантажити події зв'язку
tui-event-agent-model-label-fetch-failed = Не вдалося завантажити модель агента { $agent_id }
tui-event-skill-install-failed = Не вдалося встановити { $slug }
tui-event-skill-install-not-available-in-process = Встановлення скілів недоступне в інпроцес-режимі
tui-event-skill-uninstall-failed = Не вдалося видалити { $name }
tui-event-skill-uninstall-not-available-in-process = Видалення скілів недоступне в інпроцес-режимі
tui-event-security-verification-complete = Верифікацію завершено
tui-event-security-chain-not-applicable = Інпроцес-режим: ланцюжок незастосовний
tui-event-provider-save-key-failed = Не вдалося зберегти ключ для { $name }
tui-event-provider-key-management-not-available-in-process = Управління ключами провайдерів недоступне в інпроцес-режимі
tui-event-vault-not-available-in-process = Управління ключами сховища недоступне в інпроцес-режимі
tui-event-vault-save-failed = Не вдалося зберегти { $key }
tui-event-vault-delete-failed = Не вдалося очистити { $key }
tui-event-vault-list-failed = Не вдалося завантажити ключі сховища
tui-event-backups-list-failed = Не вдалося завантажити резервні копії
tui-event-backups-need-daemon = Для резервних копій потрібен запущений демон
tui-event-backup-create-failed = Не вдалося створити резервну копію
tui-event-backup-delete-failed = Не вдалося видалити резервну копію { $filename }
tui-event-backup-restore-failed = Не вдалося відновити з { $filename }
tui-event-provider-delete-key-failed = Не вдалося видалити ключ для { $name }
tui-event-provider-connection-ok = З'єднання встановлено
tui-event-provider-test-failed = Тест не пройшов
tui-event-provider-test-not-available-in-process = Тестування провайдерів недоступне в інпроцес-режимі
tui-event-models-load-failed = Не вдалося завантажити каталог моделей
tui-event-models-not-available-in-process = Налаштування моделей потребує запущеного демона й недоступне в режимі in-process
tui-event-model-limits-save-failed = Не вдалося зберегти ліміти для { $model }
tui-event-model-limits-reset-failed = Не вдалося повернути ліміти для { $model }
tui-event-hand-activation-failed = Не вдалося активувати
tui-event-hand-activation-failed-error = Помилка активації: { $error }
tui-event-hand-deactivate-failed = Не вдалося деактивувати { $instance_id }
tui-event-hand-deactivate-failed-error = Помилка деактивації: { $error }
tui-event-hand-invalid-instance-id = Недійсний ID інстансу: { $error }
tui-event-hand-pause-failed = Не вдалося зупинити { $instance_id }
tui-event-hand-pause-failed-error = Помилка зупинки: { $error }
tui-event-hand-resume-failed = Не вдалося відновити { $instance_id }
tui-event-hand-resume-failed-error = Помилка відновлення: { $error }
tui-event-extension-install-failed = Не вдалося встановити { $id }
tui-event-extension-install-not-supported = Встановлення через інпроцес-режим не підтримується — використовуйте CLI
tui-event-extension-remove-failed = Не вдалося видалити { $id }
tui-event-extension-remove-not-supported = Видалення через інпроцес-режим не підтримується — використовуйте CLI
tui-event-extension-reconnect-failed = Не вдалося перепідключити { $id }
tui-event-extension-reconnect-not-supported = Перепідключення через інпроцес-режим не підтримується
tui-event-comms-message-sent = Повідомлення надіслано
tui-event-comms-send-failed = Не вдалося надіслати
tui-event-comms-send-not-supported-in-process = Надсилання не підтримується в інпроцес-режимі
tui-event-comms-task-posted = Завдання опубліковано
tui-event-comms-post-failed = Не вдалося опублікувати
tui-event-comms-post-not-supported-in-process = Публікація завдань не підтримується в інпроцес-режимі
tui-event-stream-connection-failed = З'єднання не вдалося: { $error }
tui-event-agent-spawn-failed-fallback = Не вдалося запустити агента

# tui/mod.rs
tui-mod-session-deleted = Сесію { $id } видалено.
tui-mod-saved-key = Ключ збережено: { $key }
tui-mod-deleted-key = Ключ видалено: { $key }
tui-mod-skill-installed = Встановлено: { $name }
tui-mod-skill-uninstalled = Видалено: { $name }
tui-mod-key-saved-for = Ключ збережено для { $name }
tui-mod-vault-key-saved = { $key } збережено
tui-mod-vault-key-deleted = { $key } очищено
tui-mod-vault-key-saved-env-override = { $key } збережено, але демон читає його зі свого середовища — збережене значення не використовується
tui-mod-vault-key-deleted-env-override = { $key } очищено зі сховища, але демон і далі читає його зі свого середовища — нічого не відкликано
tui-mod-key-deleted-for = Ключ видалено для { $name }
tui-mod-backup-created = Резервну копію створено: { $filename }
tui-mod-backup-deleted = Резервну копію видалено: { $filename }
tui-mod-backup-restored = Відновлено { $files } файлів з { $filename }. Перезапустіть демон, щоб застосувати всі зміни.
tui-mod-backup-restored-with-errors = Відновлено { $files } файлів з { $filename }, { $errors } не вдалося. Перезапустіть демон, щоб застосувати всі зміни.
tui-mod-hand-activated = Активовано: { $name }
tui-mod-hand-deactivated = Деактивовано: { $id }
tui-mod-hand-paused = Hands призупинено
tui-mod-hand-resumed = Hands відновлено
tui-mod-extension-installed = Встановлено: { $id }
tui-mod-extension-removed = Видалено: { $id }
tui-mod-extension-reconnected = Перепідключено { $id }: скілів { $tools }
tui-mod-no-agents-running = Немає запущених агентів.
tui-mod-agent-killed = Агента "{ $name }" примусово зупинено.
tui-mod-failed-kill-agent = Не вдалося примусово зупинити агента "{ $name }".
tui-mod-invalid-manifest = Недійсний маніфест: { $error }
tui-mod-spawn-failed = Помилка запуску: { $error }
tui-mod-help-help = /help         — показати цю довідку
tui-mod-help-model = /model        — відкрити вибір моделі (Ctrl+M)
tui-mod-help-model-arg = /model <name> — переключитися на модель напряму
tui-mod-help-status = /status       — інформація про з'єднання та агента
tui-mod-help-agents = /agents       — список запущених агентів
tui-mod-help-clear = /clear        — очистити історію чату
tui-mod-help-new = /new          — скинути сесію (почати заново)
tui-mod-help-kill = /kill         — завершити роботу поточного агента
tui-mod-help-exit = /exit         — завершити сесію чату
tui-mod-status-mode-daemon = Режим: демон ({ $url })
tui-mod-status-agent = Агент: { $name }
tui-mod-status-mode-inprocess = Режим: вбудоване ядро
tui-mod-status-agents-count = Агенти: { $count }
tui-mod-status-mode-disconnected = Режим: відключено
tui-mod-chat-history-cleared = Історію чату очищено.
tui-mod-session-reset = Сесію скинуто — починаємо заново.
tui-mod-session-reset-failed = Не вдалося скинути сесію.
tui-mod-available-hands = Доступні Hands ({ $count }):
tui-mod-active-hands = Активні Hands ({ $count }):
tui-mod-hands-info-requires-inprocess = Інформація про Hands вимагає інпроцес-режиму. Використовуйте вкладку Hands.
tui-mod-unknown-command = Невідома команда: { $command }. Введіть /help
tui-mod-error-symbol =  ✘ { $error }
tui-mod-press-ctrl-c-again-to-quit = Натисніть Ctrl+C ще раз для виходу
tui-mod-ctrl-c-status-bar = Ctrl+C×2 вихід  Tab/Ctrl+←→ вкладка
tui-mod-trigger-deleted = Тригер { $id } видалено.
tui-mod-agent-killed-status = Агента { $id } примусово зупинено.
tui-mod-agent-kill-failed = Не вдалося примусово зупинити: { $error }
tui-mod-agent-skills-updated = Скіли оновлено для агента { $id }.
tui-mod-agent-mcp-updated = Сервери MCP оновлено для агента { $id }.
tui-mod-agent-channels-updated = Канали оновлено для агента { $id }.
tui-mod-agent-workspaces-updated = Спільні папки оновлено для агента { $id }.
tui-mod-ready = Готово
tui-mod-setup = Налаштування
tui-mod-workflow-created = Воркфлоу створено!
tui-mod-trigger-created = Тригер створено!
tui-tab-dashboard = Дашборд
tui-tab-agents = Агенти
tui-tab-chat = Чат
tui-tab-sessions = Сесії
tui-tab-workflows = Потоки
tui-tab-triggers = Тригери
tui-tab-goals = Цілі
tui-tab-memory = Пам'ять
tui-tab-models = Моделі
tui-tab-skills = Скіли
tui-tab-hands = Hands
tui-tab-extensions = Розш
tui-tab-templates = Шабл
tui-tab-peers = Піри
tui-tab-comms = Зв'язок
tui-tab-security = Безп
tui-tab-audit = Аудит
tui-tab-usage = Використання
tui-tab-settings = Конфіг
tui-tab-logs = Логи
# welcome.rs
tui-welcome-menu-connect = Підключитися до демона
tui-welcome-menu-connect-hint = взаємодія з активними агентами через API
tui-welcome-menu-chat = Швидкий чат
tui-welcome-menu-chat-hint = локальний запуск ядра без демона
tui-welcome-menu-setup = Майстер налаштування
tui-welcome-menu-setup-hint = налаштування провайдерів та каналів
tui-welcome-menu-exit = Вихід
tui-welcome-menu-exit-hint = вийти з LibreFang
tui-welcome-tagline = Операційна система агентів
tui-welcome-ctrl-c-quit = Натисніть Ctrl+C ще раз для виходу
tui-welcome-hint-bar = ↑↓ навігація  enter вибір  q вихід
tui-welcome-checking-daemon = Перевірка демона…
tui-welcome-agent-count =
    { $count ->
        [one]  • { $count } агент
        [few]  • { $count } агенти
       *[other]  • { $count } агентів
    }
tui-welcome-daemon-status = Демон { $url }
tui-welcome-no-daemon = Демон не запущений
tui-welcome-provider = Провайдер: { $provider }
tui-welcome-no-api-keys = Немає API-ключів
tui-welcome-run-hint-prefix =  — запустіть 
tui-welcome-setup-complete = Налаштування завершено!

# sessions.rs
tui-sessions-title = Сесії
tui-sessions-filter = (фільтр: "{ $query }")
tui-sessions-count =
    { $count ->
        [one] { $count } сесія
        [few] { $count } сесії
        [many] { $count } сесій
       *[other] { $count } сесій
    }
tui-sessions-header-agent = Агент
tui-sessions-header-id = ID сесії
tui-sessions-header-msgs = Повід.
tui-sessions-header-created = Створено
tui-sessions-loading = Завантаження сесій…
tui-sessions-empty = Сесій ще немає. Почніть чат, щоб створити її.
tui-sessions-delete-confirm = Видалити цю сесію? [y] Так  [будь-яка клавіша] Скасувати
tui-sessions-hints = ↑↓ Навігація  Enter Відкрити  d Видалити  / Пошук  r Оновити

# models.rs
tui-models-title = Моделі
tui-models-count =
    { $count ->
        [one] 1 модель
        [few] { $count } моделі
       *[other] { $count } моделей
    }
tui-models-header-model = Модель
tui-models-header-provider = Провайдер
tui-models-header-window = Вікно
tui-models-header-catalog = Каталог
tui-models-header-max-output = Макс. вивід
tui-models-loading = Завантаження каталогу моделей…
tui-models-empty = Немає моделей. Налаштуйте провайдера в Налаштуваннях або додайте модель через `librefang model add`.
tui-models-window-unknown = невідоме
tui-models-hints = ↑↓ Навігація  / Фільтр  e Редагувати ліміти  d Повернути до каталогу  r Оновити
tui-models-status-no-override = Для цієї моделі немає перевизначення — нічого повертати.
tui-models-status-saved = Ліміти для { $model } збережено
tui-models-status-reset = { $model } повернуто до значень каталогу
tui-models-field-context-window = Контекстне вікно
tui-models-field-max-output = Макс. токенів виводу
tui-models-field-cleared = (очищено — використовується каталог)
tui-models-field-catalog-hint = каталог: { $value }
tui-models-edit-explainer = Діє для кожного агента на цій моделі та зберігається після синхронізації реєстру.
tui-models-edit-not-max-tokens = Контекстне вікно — це загальний бюджет моделі, а не ліміт виводу на одну відповідь.
tui-models-edit-hints = Tab Змінити поле  0-9 Ввід  Enter Зберегти  Esc Скасувати

# peers.rs
tui-peers-title = Піри
tui-peers-network = Мережа пірів OFP
tui-peers-count =
    { $count ->
        [one] { $count } пір
        [few] { $count } піри
        [many] { $count } пірів
       *[other] { $count } пірів
    }
tui-peers-header-node-id = ID вузла
tui-peers-header-name = Назва
tui-peers-header-address = Адреса
tui-peers-header-status = Статус
tui-peers-header-agents = Агенти
tui-peers-header-protocol = Протокол
tui-peers-status-active = Активний
tui-peers-status-offline = Офлайн
tui-peers-status-pending = Очікування
tui-peers-loading = Пошук пірів…
tui-peers-empty = Немає підключених пірів. Увімкніть OFP-мережу в config.toml.
tui-peers-hints = ↑↓ Навігація  r Оновити  (автооновлення кожні 15 с)

# usage.rs
tui-usage-title = Використання
tui-usage-hints = [1] Зведення  [2] За моделями  [3] За агентами  [r] Оновити
tui-usage-tab-summary = 1 Зведення
tui-usage-tab-model = 2 За моделями
tui-usage-tab-agent = 3 За агентами
tui-usage-loading = Завантаження даних використання…
tui-usage-loading-simple = Завантаження…
tui-usage-card-input = Вхідні токени
tui-usage-card-output = Вихідні токени
tui-usage-card-cost = Загальна вартість
tui-usage-card-calls = API-запити
tui-usage-header-model = Модель
tui-usage-header-input = Вхідні токени
tui-usage-header-output = Вихідні токени
tui-usage-header-cost = Вартість
tui-usage-header-calls = Запити
tui-usage-header-agent = Агент
tui-usage-header-total-tokens = Всього токенів
tui-usage-header-tool-calls = Виклики інструментів
tui-usage-empty = Немає даних про використання. Надішліть повідомлення, щоб побачити статистику.

# hands.rs
tui-hands-title = Hands
tui-hands-tab-marketplace = Маркетплейс
tui-hands-tab-active = Активні
tui-hands-loading = Завантаження Hands…
tui-hands-loading-active = Завантаження активних Hands…
tui-hands-empty-marketplace = Не завантажено жодного визначення Hands.
tui-hands-empty-active = Немає активних Hands. Натисніть [1], щоб переглянути маркетплейс.
tui-hands-status-ready = Готово
tui-hands-status-setup = Налаштування
tui-hands-status-active = Активний
tui-hands-status-paused = Призупинено
tui-hands-status-unknown = Невідомо
tui-hands-hints-marketplace =   [↑↓] Навігація  [a/Enter] Активувати  [r] Оновити
tui-hands-hints-active =   [↑↓] Навігація  [p] Пауза/Старт  [d] Деактивувати  [r] Оновити
tui-hands-confirm-deactivate =   Деактивувати цей Hand? [y] Так  [будь-яка клавіша] Скасувати
tui-hands-header-name = Назва
tui-hands-header-category = Категорія
tui-hands-header-status = Статус
tui-hands-header-description = Опис
tui-hands-header-agent = Агент
tui-hands-header-hand = Hand
tui-hands-header-since = Час запуску
tui-hands-category-content = Контент
tui-hands-category-security = Безпека
tui-hands-category-development = Розробка
tui-hands-category-productivity = Продуктивність

# logs.rs
tui-logs-title = Логи
tui-logs-badge-auto = авто
tui-logs-badge-paused = пауза
tui-logs-label-level = Рівень
tui-logs-filter-all = Всі
tui-logs-filter-error = Помилки
tui-logs-filter-warn = Попередження
tui-logs-filter-info = Інфо
tui-logs-filter-active =   │ фільтр: "{ $query }"
tui-logs-entries-count =   │ { $count } записів
tui-logs-header-timestamp = Мітка часу
tui-logs-header-level = Рівень
tui-logs-header-action = Дія
tui-logs-header-agent = Агент
tui-logs-header-detail = Деталі
tui-logs-loading = Завантаження логів…
tui-logs-empty = Немає записів у логах. Запустіть демон, щоб побачити логи.
tui-logs-hints =   [↑↓] Навігація  [f] Рівень фільтра  [/] Пошук  [a] Автооновлення  [r] Оновити

# security.rs
tui-security-title = Безпека
tui-security-active-features =   { $active }/{ $total } функцій безпеки активно
tui-security-sections-sub =   │  Базові · Налаштовувані · Моніторинг
tui-security-section-core = Базова безпека
tui-security-section-configurable = Налаштовувані компоненти
tui-security-section-monitoring = Моніторинг
tui-security-header-feature = Компонент
tui-security-header-status = Статус
tui-security-header-description = Опис
tui-security-status-active = Активно
tui-security-status-inactive = Неактивно
tui-security-verifying = Перевірка ланцюжка аудиту…
tui-security-verify-prompt = Натисніть [v], щоб перевірити цілісність ланцюжка аудиту
tui-security-verify-success = Ланцюжок аудиту верифіковано
tui-security-verify-failed = Помилка верифікації ланцюжка аудиту
tui-security-hints =   [↑↓] Прокрутка  [v] Верифікація ланцюжка  [r] Оновити
tui-security-feat-path-traversal-name = Захист від обходу шляху
tui-security-feat-path-traversal-desc = safe_resolve_path блокує атаки типу ../../
tui-security-feat-ssrf-name = Захист від SSRF
tui-security-feat-ssrf-desc = Блокує приватні IP-адреси та метадані в HTTP-запитах
tui-security-feat-subprocess-name = Ізоляція підпроцесів
tui-security-feat-subprocess-desc = env_clear() + вибіркові змінні для дочірніх процесів
tui-security-feat-wasm-name = Подвійний лічильник WASM
tui-security-feat-wasm-desc = Контроль ліміту палива (fuel) та переривання епох потоком-вартівником
tui-security-feat-capability-name = Успадкування спроможностей
tui-security-feat-capability-desc = validate_capability_inheritance запобігає підвищенню привілеїв
tui-security-feat-secret-name = Обнулення секретів
tui-security-feat-secret-desc = Zeroizing<String> автоматично стирає API-ключі з пам'яті
tui-security-feat-ed25519-name = Підпис маніфестів Ed25519
tui-security-feat-ed25519-desc = Підписані маніфести агентів із верифікацією через Ed25519
tui-security-feat-taint-name = Відстеження забруднення даних
tui-security-feat-taint-desc = Відстеження інформаційних потоків між межами інструментів
tui-security-feat-ofp-name = Авторизація мережі OFP
tui-security-feat-ofp-desc = Взаємна автентифікація HMAC-SHA256 із сіллю (nonce)
tui-security-feat-rbac-name = Багатокористувацький RBAC
tui-security-feat-rbac-desc = Рольове керування доступом із ієрархією користувачів
tui-security-feat-rate-name = Обмеження частоти запитів
tui-security-feat-rate-desc = Обмежувач швидкості GCRA з урахуванням вартості токенів
tui-security-feat-headers-name = Заголовки безпеки
tui-security-feat-headers-desc = Мідлвар для CSP, X-Frame-Options та HSTS
tui-security-feat-merkle-name = Аудит-лог Меркла
tui-security-feat-merkle-desc = Журнал аудиту на базі хеш-ланцюга з виявленням втручань
tui-security-feat-heartbeat-name = Монітор активності
tui-security-feat-heartbeat-desc = Фонові перевірки стану (health checks) з лімітами перезапуску
tui-security-feat-prompt-name = Сканер ін'єкцій у промптах
tui-security-feat-prompt-desc = Виявляє спроби обходу інструкцій та витоку даних

# templates.rs
tui-templates-title = Типи Агентів
tui-templates-cat-all = Всі
tui-templates-cat-general = Загальні
tui-templates-cat-development = Розробка
tui-templates-cat-research = Дослідження
tui-templates-cat-writing = Письмо
tui-templates-cat-business = Бізнес
tui-templates-cat-custom = Власні
tui-templates-header-template = Тип агента
tui-templates-header-category = Категорія
tui-templates-header-provider-model = Провайдер/Модель
tui-templates-header-description = Опис
tui-templates-loading = Завантаження типів агентів…
tui-templates-empty = Немає доступних типів агентів.
tui-templates-detail-provider =   Провайдер: { $provider }/{ $model }  
tui-templates-hints =   [↑↓] Навігація  [Enter] Запустити Агента  [f] Фільтр категорій  [r] Оновити  [R] Відновити  [v] Історія версій
tui-templates-promote-only-custom = До реєстру можна просувати лише власні типи агентів
tui-templates-promoting = Просування '{ $name }' до реєстру…
tui-templates-promoted = PR реєстру відкрито: { $url }
tui-templates-promote-failed = Не вдалося просунути '{ $name }': { $error }
tui-templates-provider-not-configured = Провайдер '{ $provider }' не налаштований. Спочатку встановіть API-ключ у Налаштуваннях.
tui-templates-manifest-unavailable = Не вдалося завантажити маніфест для '{ $name }'. Перевірте журнал демона.
tui-templates-restore-invalid-name = Недійсна назва шаблону
tui-templates-restore-success = Відновлено з реєстру
tui-templates-restore-daemon-only = Відновлення з реєстру потребує режиму демона
tui-templates-restore-custom-only = Відновлення з реєстру доступне лише для власних шаблонів

tui-templates-confirm-restore = Перезаписати цей тип агента копією з реєстру? [y] Так  [будь-яка клавіша] Скасувати
tui-templates-confirm-restore-version = Відкотити цей тип агента до вибраної версії? [y] Так  [будь-яка клавіша] Скасувати
tui-templates-restore-ok = ✓ { $name }: { $message }
tui-templates-restore-fail = ✗ { $name }: { $message }
tui-templates-restoring = Відновлення { $name } з реєстру…
tui-templates-restore-failed = Не вдалося відновити з реєстру
tui-templates-history-failed = Не вдалося завантажити історію версій
tui-templates-history-loading = Завантаження історії версій для { $name }…
tui-templates-history-daemon-only = Історія версій потребує режиму демона
tui-templates-history-title = Історія версій для { $name }
tui-templates-history-col-id = ID версії
tui-templates-history-col-created = Створено
tui-templates-history-col-source = Джерело
tui-templates-history-error = Не вдалося завантажити історію версій: { $detail }
tui-templates-history-shape = Відповідь демона з історією версій має несподівану форму
tui-templates-history-empty = Історія версій недоступна
tui-templates-history-manifest-only = Історія версій доступна лише для власних шаблонів
tui-templates-source-toml = Редагування TOML
tui-templates-source-create = Створено
tui-templates-source-dashboard = Зміна через дашборд
tui-templates-source-registry-restore = Відновлено з реєстру
tui-templates-source-pre-registry-restore = Знімок до відновлення
tui-templates-source-restore = Відновлено
tui-templates-source-agent-tool = Інструмент агента
tui-templates-source-unknown = Невідоме джерело
tui-templates-version-restoring = Відновлення { $name } до вибраної версії…
tui-templates-version-restore-failed = Не вдалося відновити версію
tui-templates-history-hints = [Esc] Назад  [↑↓] Навігація  [Enter] Відновити
tui-templates-name-general-assistant = Загальний Асистент
tui-templates-desc-general-assistant = Універсальний AI-помічник для повсякденних завдань
tui-templates-name-code-helper = Код-Помічник
tui-templates-desc-code-helper = Програмний асистент для огляду та відлагодження коду
tui-templates-name-researcher = Дослідник
tui-templates-desc-researcher = Глибокий аналіз і дослідження з веб-пошуком
tui-templates-name-writer = Письменник
tui-templates-desc-writer = Асистент для створення творчих і технічних текстів
tui-templates-name-data-analyst = Аналітик Даних
tui-templates-desc-data-analyst = Аналіз даних, візуалізація та SQL-запити
tui-templates-name-devops-engineer = DevOps-Інженер
tui-templates-desc-devops-engineer = Допомога з інфраструктурою, CI/CD та розгортанням
tui-templates-name-customer-support = Підтримка Клієнтів
tui-templates-desc-customer-support = Професійний агент обслуговування клієнтів
tui-templates-name-tutor = Репетитор
tui-templates-desc-tutor = Терплячий навчальний асистент для вивчення будь-якого предмета
tui-templates-name-api-designer = API-Дизайнер
tui-templates-desc-api-designer = Проектування REST/GraphQL API та створення документації
tui-templates-name-meeting-notes = Протокол Зустрічі
tui-templates-desc-meeting-notes = Транскрипція зустрічей, резюме та завдання до виконання

# audit.rs
tui-audit-title = Аудиторський слід
tui-audit-filter-all = Всі
tui-audit-filter-spawn = Агента створено
tui-audit-filter-kill = Агента зупинено
tui-audit-filter-tool = Виклик тули
tui-audit-filter-network = Мережа
tui-audit-filter-shell = Команда оболонки
tui-audit-action-spawn = Агента створено
tui-audit-action-kill = Агента зупинено
tui-audit-action-tool = Виклик тули
tui-audit-action-network = Доступ до мережі
tui-audit-action-shell = Запуск оболонки
tui-audit-action-denied = Доступ заборонено
tui-audit-action-config = Конфігурацію змінено
tui-audit-label-filter = Фільтр:
tui-audit-entries-count = записів: { $count }
tui-audit-header-timestamp = Часова мітка
tui-audit-header-action = Дія
tui-audit-header-agent = Агент
tui-audit-header-hash = Хеш
tui-audit-header-detail = Деталі
tui-audit-loading = Завантаження аудиторського сліду…
tui-audit-empty = Немає записів аудиту. Тут з'являтимуться дії агентів.
tui-audit-chain-unverified = Ланцюжок: не верифіковано
tui-audit-chain-verified = Ланцюжок: верифіковано
tui-audit-chain-failed = Ланцюжок: помилка верифікації
tui-audit-hints =   [↑↓] Навігація  [f] Фільтр  [v] Верифікація ланцюжка  [r] Оновити

# dashboard.rs
tui-dashboard-title = Панель приладів
tui-dashboard-hints =   [r] Оновити  [a] Агенти  [↑↓] Прокрутка  [PgUp/PgDn] Швидка прокрутка
tui-dashboard-dreams-title = DREAMS
tui-dashboard-auto-dream-enabled = auto-dream увімкнено
tui-dashboard-auto-dream-disabled = auto-dream вимкнено
tui-dashboard-dream-details = фаза={ $phase }  інструменти={ $tools }  пам'ять={ $mems }
tui-dashboard-stat-agents = АГЕНТИ
tui-dashboard-stat-uptime = ЧАС РОБОТИ
tui-dashboard-stat-provider = ПРОВАЙДЕР
tui-dashboard-stat-model = МОДЕЛЬ
tui-dashboard-audit-time = Час
tui-dashboard-audit-agent = Агент
tui-dashboard-audit-action = Дія
tui-dashboard-audit-detail = Деталі
tui-dashboard-loading = Завантаження…
tui-dashboard-no-audit = Немає записів аудиту.

# comms.rs
tui-comms-title = Зв'язок
tui-comms-tab-topology = Топологія ({ $agents } агентів, { $edges } зв'язків)
tui-comms-tab-events = Події ({ $count })
tui-comms-hints =   [s] надіслати  [t] таска  [r] оновити  [Tab] фокус  [↑↓] прокрутка
tui-comms-loading = Завантаження топології…
tui-comms-empty = Немає запущених агентів. Запустіть агентів, щоб побачити зв'язки.
tui-comms-events-empty = Немає подій між агентами. Активність з'явиться тут.
tui-comms-modal-send-title =  Надіслати повідомлення 
tui-comms-modal-send-from = Від кого (ID агента):
tui-comms-modal-send-to = Кому (ID агента):
tui-comms-modal-send-msg = Повідомлення:
tui-comms-modal-send-hints = [Tab] поле  [Enter] надіслати  [Esc] скасувати
tui-comms-modal-task-title =  Створити таску 
tui-comms-modal-task-title-field = Назва:
tui-comms-modal-task-desc = Опис:
tui-comms-modal-task-assign = Призначити (ID агента, опціонально):
tui-comms-modal-task-hints = [Tab] поле  [Enter] створити  [Esc] скасувати

# settings.rs
tui-settings-title = Налаштування
tui-settings-hints-input =   [Enter] Зберегти  [Esc] Скасувати
tui-settings-hints-providers =   [↑↓] Навігація  [e] Встановити ключ  [d] Видалити ключ  [t] Тест  [r] Оновити
tui-settings-hints-models =   [↑↓] Навігація  [r] Оновити
tui-settings-hints-tools =   [↑↓] Навігація  [r] Оновити
tui-settings-tab-providers = 1 Провайдери
tui-settings-tab-models = 2 Моделі
tui-settings-tab-tools = 3 Інструменти
tui-settings-providers-header-provider = Провайдер
tui-settings-providers-header-status = Статус
tui-settings-providers-header-env = Змінна оточення
tui-settings-providers-loading = Завантаження провайдерів…
tui-settings-providers-empty = Немає налаштованих провайдерів. Виконайте `librefang init` для налаштування.
tui-settings-providers-status-online = В мережі ({ $ms }мс)
tui-settings-providers-status-offline = Поза мережею
tui-settings-providers-status-local = Локально
tui-settings-providers-status-configured = Налаштовано
tui-settings-providers-status-notset = Не встановлено
tui-settings-providers-input-prompt = Введіть API ключ для { $provider }: 
tui-settings-providers-latency = Затримка: { $ms }мс
tui-settings-models-header-id = ID моделі
tui-settings-models-header-provider = Провайдер
tui-settings-models-header-tier = Рівень
tui-settings-models-header-context = Контекст
tui-settings-models-header-cost = Вартість (вхід/вихід за 1M)
tui-settings-models-loading = Завантаження моделей…
tui-settings-models-empty = Немає доступних моделей.
tui-settings-tools-header-name = Назва інструменту
tui-settings-tools-header-desc = Опис
tui-settings-tools-empty = Немає доступних інструментів.
tui-settings-tab-backups = 4 Резервні копії
tui-settings-hints-backups =   [↑↓] Навігація  [c] Створити  [Enter] Відновити  [d] Видалити  [r] Оновити
tui-settings-hints-restore =   [↑↓] Рух  [Space] Перемкнути  [Enter] Відновити  [Esc] Скасувати
tui-settings-backups-header-filename = Архів
tui-settings-backups-header-size = Розмір
tui-settings-backups-header-created = Створено
tui-settings-backups-header-components = Компоненти
tui-settings-backups-loading = Завантаження резервних копій…
tui-settings-backups-empty = Резервних копій ще немає. Натисніть [c], щоб створити.
tui-settings-backups-creating = Створення резервної копії…
tui-settings-backups-delete-confirm =   Видалити цю резервну копію? [y] Так  [будь-яка клавіша] Скасувати
tui-settings-tab-vault = 7 Сховище
tui-settings-hints-vault =   [↑↓] Навігація  [e] Задати значення  [d] Очистити  [r] Оновити
tui-settings-vault-header-key = КЛЮЧ
tui-settings-vault-header-status = СТАН
tui-settings-vault-loading = Завантаження ключів сховища...
tui-settings-vault-empty = Цей демон не надає ключів сховища, доступних для запису
tui-settings-vault-status-set = Встановлено
tui-settings-vault-status-notset = Не встановлено
tui-settings-vault-status-env = Перевизначено середовищем
tui-settings-vault-input-prompt = Введіть нове значення для { $key }
tui-settings-vault-note = Збережені значення більше не показуються. [e] замінити, [d] очистити.
tui-settings-vault-note-env-override = { $keys } надходить із власного середовища демона, яке має перевагу над сховищем. [e] і [d] змінюють збережену копію, а не облікові дані, які використовує демон.
tui-settings-vault-delete-confirm =   Очистити цей ключ сховища? [y] Так  [будь-яка клавіша] Скасувати
tui-settings-backups-restore-title = Відновлення { $filename }
tui-settings-backups-restore-warning = Відновлення перезаписує наявний стан. Після нього перезапустіть демон.
tui-settings-backups-restore-keep-config = Зберегти config.toml цієї машини (режим клону)
tui-settings-backups-restore-all = Вибрано весь вміст архіву.
tui-settings-backups-restore-none = Виберіть хоча б один компонент або натисніть [Esc], щоб скасувати.
tui-settings-tab-auxiliary = 5 Допоміжні завдання
tui-settings-hints-auxiliary =   [↑↓] Навігація  [Enter] Редагувати ланцюжок  [r] Оновити  [Esc] Скасувати
tui-settings-auxiliary-header-task = Завдання
tui-settings-auxiliary-header-chain = Резервний ланцюжок
tui-settings-auxiliary-loading = Завантаження конфігурації допоміжних завдань…
tui-settings-auxiliary-empty = Допоміжних завдань не налаштовано.
tui-settings-auxiliary-not-configured = (не налаштовано)
tui-settings-auxiliary-editing = Редагування ланцюжка для { $task } (provider:model через кому):
# chat.rs
tui-chat-input-staged =   ({ $count } відкладено)
tui-chat-hints-modelpicker =     [↑↓] Навігація  [Enter] Вибрати  [Esc] Закрити  [type] Фільтр
tui-chat-hints-streaming =     [Enter] Додати  [↑↓] Прокрутка  [Esc] Зупинити
tui-chat-hints-history =     [Enter] Надіслати  [↑↓] Історія  [PgUp/PgDn] Прокрутка  [Esc] Назад
tui-chat-hints-normal =     [Enter] Надіслати  [Ctrl+M] Моделі  [↑↓] Історія  [PgUp/PgDn] Прокрутка  [Esc] Назад
tui-chat-modelpicker-title =  Зміна моделі 
tui-chat-modelpicker-empty = Моделей не знайдено
tui-chat-welcome-ready = Готовий до спілкування
tui-chat-welcome-suggest =   Спробуйте запитати:
tui-chat-welcome-q1 = "Поясни цю кодову базу"
tui-chat-welcome-q2 = "Напиши юніт-тест для..."
tui-chat-welcome-q3 = "Що робить ця функція?"
tui-chat-welcome-footer =   Введіть /help для команд  •  Ctrl+M для зміни моделі
tui-chat-tokens-estimated =   ~{ $count } токенів
tui-chat-tokens-detail =   [токенів: { $in } вхідних / { $out } вихідних{ $cost }]
tui-chat-tool-input = вхід: 
tui-chat-tool-error = помилка: 
tui-chat-tool-result = результат: 
tui-chat-tool-running = виконується…
tui-chat-thinking = думає…
tui-chat-mode-daemon = демон
tui-chat-mode-inprocess = вбудований

# free_provider_guide.rs
tui-guide-hint-groq = безкоштовний рівень, надшвидка генерація
tui-guide-hint-gemini = безкоштовний рівень, щедра квота (Google акаунт)
tui-guide-hint-deepseek = 5 млн безкоштовних токенів для нових акаунтів
tui-guide-label-apikey =  API ключ 
tui-guide-warn-env = .env: { $error }

# init_wizard.rs
tui-init-welcome-tagline = Операційна система агентів
tui-init-welcome-sec1 = Пісочниця для виконання, WASM-ізоляція, SSRF-захист
tui-init-welcome-sec2 = Підписані маніфести, журнал аудиту, taint-трекінг
tui-init-welcome-sec3 = RBAC, перевірка спроможностей, очищення секретів
tui-init-welcome-sec4 = API-ключі ніколи не логуються, права доступу 0600
tui-init-welcome-resp1 = Агенти можуть виконувати код, мати доступ до мережі
tui-init-welcome-resp2 = та діяти від вашого імені.
tui-init-welcome-resp-warn = Ви несете відповідальність за те, що вони роблять.
tui-init-welcome-hints =   [Enter] Я розумію    [Esc] Скасувати
tui-init-migrate-checking =   Перевірка наявності встановлених версій...
tui-init-migrate-openfang-detected =   Виявлено встановлений OpenFang
tui-init-migrate-openclaw-detected =   Виявлено встановлений OpenClaw
tui-init-migrate-openfang-summary = Конфігурація та дані OpenFang
tui-init-migrate-openclaw-agents = { $count } агентів ({ $names })
tui-init-migrate-openclaw-no-agents = Немає агентів
tui-init-migrate-openclaw-channels = { $count } каналів ({ $names })
tui-init-migrate-openclaw-no-channels = Немає каналів
tui-init-migrate-openclaw-skills = { $count } скілів
tui-init-migrate-openclaw-no-skills = Немає скілів
tui-init-migrate-openclaw-memory = Файли пам'яті
tui-init-migrate-openclaw-no-memory = Немає файлів пам'яті
tui-init-migrate-openclaw-config = Конфігурація
tui-init-migrate-opt-yes = Так
tui-init-migrate-opt-yes-desc = перенести налаштування та дані
tui-init-migrate-opt-no = Ні
tui-init-migrate-opt-no-desc = почати з чистого аркуша
tui-init-migrate-hints =   [↑↓] Навігація  [Enter] Вибрати  [Esc] Пропустити
tui-init-migrate-running-openfang =  Міграція з OpenFang...
tui-init-migrate-running-openclaw =  Міграція з OpenClaw...
tui-init-migrate-done-failed = Міграція не вдалася: { $error }
tui-init-migrate-done-config = Конфігурацію перенесено
tui-init-migrate-done-agents = Імпортовано { $count } агентів ({ $names })
tui-init-migrate-done-channels = { $count } каналів ({ $names })
tui-init-migrate-done-memory = Файли пам'яті скопійовано
tui-init-migrate-done-skills = Імпортовано { $count } скілів
tui-init-migrate-done-sessions = Імпортовано { $count } сесій
tui-init-migrate-done-skipped = { $name } пропущено ({ $reason })
tui-init-migrate-done-summary =   Імпортовано: { $imported }, пропущено: { $skipped }, попереджень: { $warnings }
tui-init-migrate-done-continue =   [Enter] Продовжити  
tui-init-migrate-done-autoadvancing = (автоперехід...)
tui-init-provider-prompt =   Оберіть провайдера LLM:
tui-init-provider-cli-detected = Виявлено CLI
tui-init-provider-no-key-needed = ключ API не потрібен
tui-init-provider-local-no-key = локально, ключ не потрібен
tui-init-provider-requires-with-hint = потрібен { $env_var } ({ $hint })
tui-init-provider-requires = потрібен { $env_var }
tui-init-provider-hints =   [↑↓/jk] Навігація  [Enter] Вибрати  [Esc] Скасувати
tui-init-hint-freetier = безкоштовний тариф
tui-init-hint-cheap = дешево
tui-init-hint-fast = швидка генерація
tui-init-hint-pat = через PAT
tui-init-hint-nokey = без API-ключа
tui-init-hint-local = локально
tui-init-apikey-prompt =   Введіть ключ API для { $provider }:
tui-init-apikey-env-hint =     Або встановіть змінну оточення { $env_var }
tui-init-apikey-testing =  Тестування ключа API...
tui-init-apikey-verified = Ключ API підтверджено
tui-init-apikey-saved =     Збережено в ~/.librefang/.env
tui-init-apikey-verify-failed = Не вдалося підтвердити (може все одно працювати)
tui-init-apikey-save-failed = Підтверджено, але не вдалося зберегти в .env
tui-init-apikey-save-failed-hints =     [Enter] повторити збереження  ·  [Esc] редагувати ключ  (ключ підтверджено — на диску нічого немає)
tui-init-apikey-hints =   [Enter] Підтвердити  [Esc] Назад
tui-init-model-prompt =   Оберіть модель за замовчуванням для { $provider }:
tui-init-model-hints =   [↑↓/jk] Навігація  [Enter] Вибрати  [Esc] Назад    * = за замовчуванням
tui-init-routing-title =   Розумна маршрутизація моделей
tui-init-routing-desc1 =   Автоматично обирає потрібну модель під складність завдання.
tui-init-routing-desc2 =   Прості завдання використовують дешеві/швидкі моделі, складні —
tui-init-routing-desc3 =   передові моделі. Економить кошти без втрати якості.
tui-init-routing-opt-yes = Так
tui-init-routing-opt-yes-desc = обрати 3 моделі (швидка / збалансована / передова)
tui-init-routing-opt-no = Ні
tui-init-routing-opt-no-desc = використовувати одну модель для всього
tui-init-routing-hints =   [↑↓] Навігація  [Enter] Вибрати  [Esc] Назад
tui-init-routing-pick-hints =   [↑↓/jk] Навігація  [Enter] Вибрати  [Esc] Назад
tui-init-routing-tier-fast = Швидка
tui-init-routing-tier-balanced = Збалансована
tui-init-routing-tier-frontier = Передова
tui-init-routing-tier-fast-desc = швидкі запити, вітання, прості запитання
tui-init-routing-tier-balanced-desc = звичайна розмова, загальні завдання
tui-init-routing-tier-frontier-desc = багатокрокові міркування, генерація коду
tui-init-complete-success-daemon = Налаштування завершено — демон запущено
tui-init-complete-success = Налаштування завершено!
tui-init-complete-label-provider =   Провайдер:    
tui-init-complete-label-model =   Модель:       
tui-init-complete-label-daemon =   Демон:        
tui-init-complete-daemon-running = працює на { $url }
tui-init-complete-daemon-not-running = не запущено
tui-init-complete-daemon-pending = очікується
tui-init-complete-question =   Як ви хочете використовувати LibreFang?
tui-init-complete-desktop-desc-installed = нативне вікно з системним треєм
tui-init-complete-desktop-desc-not-installed = не встановлено
tui-init-complete-opt-desktop = Desktop-додаток
tui-init-complete-opt-desktop-badge = (рекомендовано)
tui-init-complete-opt-dashboard = Веб-панель
tui-init-complete-opt-dashboard-desc = відкривається у вашому браузері за замовчуванням
tui-init-complete-opt-chat = Чат у терміналі
tui-init-complete-opt-chat-desc = інтерактивний чат прямо тут
tui-init-complete-hints =   [↑↓/jk] Навігація  [Enter] Запустити  [1/2/3] Швидкий вибір
tui-init-step-label = { $current } з { $total }
tui-init-complete-err-no-provider = Провайдер не обраний
tui-init-complete-err-home-dir = Не вдалося визначити домашню директорію
tui-init-complete-err-write-config = Не вдалося записати конфігурацію: { $error }
tui-init-complete-err-daemon-failed = Помилка демона: { $error }
tui-init-routing-pick-prefix = Оберіть модель для
tui-init-routing-pick-suffix = ({ $step }/3):
tui-init-complete-setup-prefix = Налаштування завершено — 

# agents.rs
tui-agents-tool-file-read-desc = Читати файли
tui-agents-tool-file-write-desc = Записувати файли
tui-agents-tool-file-list-desc = Показати вміст директорії
tui-agents-tool-memory-store-desc = Зберегти дані в пам'ять агента
tui-agents-tool-memory-recall-desc = Відновити дані з пам'яті
tui-agents-tool-memory-list-desc = Показати всі збережені ключі пам'яті
tui-agents-tool-memory-delete-desc = Видалити один збережений ключ пам'яті
tui-agents-tool-web-fetch-desc = Отримувати веб-сторінки
tui-agents-tool-shell-exec-desc = Виконувати команди оболонки
tui-agents-tool-agent-send-desc = Надсилати повідомлення іншим агентам
tui-agents-tool-agent-list-desc = Показати запущених агентів

tui-agents-title-create-method = Створити агента
tui-agents-title-templates = Шаблони
tui-agents-title-custom-name = Власний — Ім'я
tui-agents-title-custom-desc = Власний — Опис
tui-agents-title-custom-prompt = Власний — Системний промпт
tui-agents-detail-tokens = Обсяг токенів  ($ оновити)
tui-agents-detail-tokens-injected = введено
tui-agents-token-usage-failed = Не вдалося завантажити обсяг токенів
tui-agents-title-custom-tools = Власний — Інструменти
tui-agents-title-custom-skills = Власний — Скіли
tui-agents-workspaces-help = a додати · d видалити · Enter редагувати · Tab/Shift+Tab поле · s зберегти · Esc назад
tui-agents-workspaces-empty = Спільних папок ще немає. Натисніть a, щоб додати.
tui-agents-workspaces-loading = Завантаження спільних папок…
tui-agents-workspaces-row-dropped = Рядок з порожньою назвою або шляхом не буде збережено. Натисніть s ще раз, щоб зберегти решту.
tui-agents-workspaces-row-invalid = Спільну теку "{ $name }" не збережено: у назві дозволені лише літери, цифри, "-" і "_", а шлях має бути відносним без "..".
tui-agents-workspaces-mode-invalid = "{ $value }" не є режимом теки; попередній збережено. Використовуйте "readonly" або "readwrite".
tui-event-workspaces-update-failed = Не вдалося оновити спільні папки
tui-event-workspaces-manifest-read-failed = Не вдалося прочитати маніфест агента
tui-event-workspaces-duplicate-name = Дублікат назви папки { $name }; кожній спільній папці потрібна унікальна назва
tui-event-workspaces-not-available-in-process = Редагування спільних папок вимагає запущеного демона.
tui-agents-title-custom-mcp = Власний — MCP-сервери
tui-agents-title-edit-channels = Редагування — Канали
tui-agents-title-spawning = Створення...
tui-agents-title-screen = Агенти
tui-agents-title-detail = Деталі агента

tui-agents-prompt-create-method =   Як би ви хотіли створити вашого агента?
tui-agents-prompt-name = Ім'я агента:
tui-agents-prompt-desc = Опис:
tui-agents-prompt-prompt = Системний промпт:
tui-agents-prompt-tools =   Оберіть інструменти (Space для перемикання):
tui-agents-prompt-skills =   Оберіть скіли (якщо нічого не вибрано = всі скіли):
tui-agents-prompt-mcp =   Оберіть MCP-сервери (якщо нічого не вибрано = всі сервери):
tui-agents-prompt-edit-skills =   Space для перемикання, Enter для збереження (нічого не вибрано = всі):
tui-agents-prompt-edit-channels =   Space для перемикання, Enter для збереження (нічого не вибрано = усі канали):
tui-agents-prompt-spawning =   Створення агента...
tui-agents-label-no-agent-selected = Агента не обрано.
tui-agents-label-none-available = (немає доступних)

tui-agents-opt-templates =   Обрати з шаблонів
tui-agents-opt-templates-desc =   (попередньо налаштовані агенти)
tui-agents-opt-custom =   Створити власного агента
tui-agents-opt-custom-desc =   (вибір імені, інструментів, промпту)

tui-agents-header-state = Статус
tui-agents-header-name = Ім'я
tui-agents-header-model = Модель
tui-agents-header-id = ID
tui-agents-opt-create-new = Створити нового агента

tui-agents-hints-filter =   [Введення] Фільтр  [Enter] Застосувати  [Esc] Скасувати пошук
tui-agents-hints-list =   [↑↓] Навігація  [Enter] Деталі  [/] Пошук  [Esc] Назад
tui-agents-title-manifest-history = Історія конфігурації
tui-agents-label-manifest-history-loading = Завантаження історії конфігурації...
tui-agents-label-manifest-history-empty = Для цього агента ще не записано жодної зміни конфігурації.
tui-agents-hints-manifest-history =   [↑↓/jk] Перегляд версій  [PgUp/PgDn] Прокрутка  [Esc] Назад
tui-agents-manifest-source-model = Зміна моделі
tui-agents-manifest-source-skills = Зміна скілів
tui-agents-manifest-source-workspaces = Зміна робочих просторів
tui-agents-manifest-source-channels = Зміна каналів
tui-agents-manifest-source-routing = Зміна маршрутизації
tui-agents-manifest-source-schedule = Зміна розкладу
tui-agents-manifest-source-tool-filters = Зміна фільтрів інструментів
tui-agents-manifest-source-mcp-servers = Зміна MCP-серверів
tui-agents-manifest-source-api = Зміна через API
tui-agents-manifest-source-provisioning = Розгорнуто
tui-agents-manifest-source-restore = Відновлено
tui-agents-manifest-source-suspend = Призупинено
tui-agents-manifest-source-resume = Відновлено роботу
tui-agents-manifest-source-suspend-persist-failed = Помилка запису призупинення
tui-agents-manifest-source-resume-persist-failed = Помилка запису відновлення
tui-agents-manifest-source-unknown = Невідоме джерело
tui-agents-hints-detail =   [s] Змінити скіли  [m] Змінити MCP  [n] Змінити канали  [w] Спільні папки  [p] Параметри моделі  [$] Токени  [h] Історія конфігурації  [c] Чат  [k] Зупинити  [Esc] Назад
tui-agents-title-model-params = Параметри моделі
tui-agents-prompt-model-params = Налаштування цього агента мають перевагу над налаштуваннями моделі. `inherit` означає налаштування моделі.
tui-agents-hints-model-params =   [←→] Змінити  [i] Успадкувати  [e] Своє значення  [Enter] Зберегти  [Esc] Скасувати
tui-agents-hints-model-params-custom =   Введіть значення  [Enter] Підтвердити  [Esc] Скасувати  (порожнє = успадкувати)
tui-agents-hints-navigate =     [↑↓] Навігація  [Enter] Обрати  [Esc] Назад
tui-agents-hints-input =     [Enter] Далі  [Esc] Назад
tui-agents-hints-tools =     [↑↓] Навігація  [Space] Перемкнути  [Enter] Створити  [Esc] Назад
tui-agents-hints-skills =     [↑↓] Навігація  [Space] Перемкнути  [Enter] Далі  [Esc] Назад
tui-agents-hints-mcp =     [↑↓] Навігація  [Space] Перемкнути  [Enter] Створити  [Esc] Назад
tui-agents-hints-save =     [↑↓] Навігація  [Space] Перемкнути  [Enter] Зберегти  [Esc] Скасувати

tui-agents-placeholder-name = мій-агент
tui-agents-placeholder-desc = Власний агент
tui-agents-placeholder-prompt = Ви — корисний помічник.
tui-agents-label-placeholder =     заповнювач: { $placeholder }

tui-agents-detail-id =   ID:       
tui-agents-detail-name =   Ім'я:     
tui-agents-detail-state =   Статус:   
tui-agents-detail-provider =   Провайдер:
tui-agents-detail-model =   Модель:   
tui-agents-detail-created =   Створено: 
tui-agents-detail-active =   Активність:
tui-agents-detail-tags =   Теги:     
tui-agents-detail-caps =   Можливості:
tui-agents-detail-parent =   Батьківський:
tui-agents-detail-children =   Дочірні:  
tui-agents-detail-skills =   Скіли:    
tui-agents-detail-mcp =   MCP:      
tui-agents-detail-channels =   Канали:   
tui-agents-detail-all-skills = [Усі скіли]
tui-agents-detail-all-servers = [Усі сервери]
tui-agents-detail-all-channels = [Усі канали]
tui-agents-detail-none = [Немає]
tui-agents-default-desc = Власний агент { $name }
tui-agents-default-prompt = Ви — { $name }, корисний помічник.

# --- Workflows screen ---
tui-workflows-title-screen = Воркфлоу
tui-workflows-header-id = ID
tui-workflows-header-name = Назва
tui-workflows-header-steps = Кроки
tui-workflows-header-created = Створено
tui-workflows-loading = Завантаження воркфлоу...
tui-workflows-empty-state = Немає визначених воркфлоу. Створіть новий за допомогою [n].
tui-workflows-create-new-option =   + Створити новий воркфлоу
tui-workflows-hints-list =   [↑↓] Навігація  [Enter] Переглянути запуски  [x] Запуск  [n] Новий  [r] Оновити
tui-workflows-title-runs = Запуски для: { $name }
tui-workflows-header-run-id = ID запуску
tui-workflows-header-state = Статус
tui-workflows-header-progress = Прогрес
tui-workflows-header-duration = Тривалість
tui-workflows-runs-empty = Запусків ще немає. Натисніть [x] у списку, щоб запустити.
tui-workflows-badge-auto = авто
tui-workflows-badge-paused = пауза
tui-workflows-hints-runs =   [↑↓] Навігація  [a] Автооновлення  [r] Оновити  [Esc] Назад
tui-workflows-title-create = Створити новий воркфлоу
tui-workflows-create-step =   Крок { $current } з { $total }
tui-workflows-label-name = Назва воркфлоу:
tui-workflows-placeholder-name = мій-воркфлоу
tui-workflows-label-desc = Опис:
tui-workflows-placeholder-desc = Що робить цей воркфлоу
tui-workflows-hint-steps = Джерело агента визначає, що означає значення: ID запущеного агента, ім'я агента або тип агента — назву шаблону, з якого агент запускається, коли жодного агента цього типу не працює. Сесія «Нова на кожен запуск» дає кроку нову сесію під час кожного запуску.
tui-workflows-label-steps = Кроки:
tui-workflows-steps-empty = Кроків ще немає. Натисніть [a], щоб додати.
tui-workflows-step-field-name = Назва кроку
tui-workflows-step-field-source = Джерело агента
tui-workflows-step-field-prompt = Промпт
tui-workflows-step-field-session = Сесія
tui-workflows-source-id = ID агента
tui-workflows-source-name = Ім'я агента
tui-workflows-source-type = Тип агента
tui-workflows-session-persistent = Постійна
tui-workflows-session-new = Нова на кожен запуск
tui-workflows-placeholder-agent-id = UUID запущеного агента
tui-workflows-placeholder-agent-name = ім'я наявного агента
tui-workflows-placeholder-agent-type = назва шаблону; запускається, якщо жоден не працює
tui-workflows-placeholder-prompt = що просить цей крок; {"{{input}}"} — вхідні дані воркфлоу
tui-workflows-steps-none = Додайте щонайменше один крок клавішею [a].
tui-workflows-step-agent-required = Крок { $step }: поле «{ $source }» є обов'язковим
tui-workflows-step-prompt-required = Крок { $step }: промпт є обов'язковим
tui-workflows-label-review = Огляд — натисніть Enter, щоб створити
tui-workflows-review-name =   Назва: 
tui-workflows-review-desc =   Опис:  
tui-workflows-review-steps =   Кроки: 
tui-workflows-hints-create-submit =   [Enter] Створити  [Esc] Назад
tui-workflows-hints-create-next =   [Enter] Далі  [Esc] Назад
tui-workflows-hints-create-steps-list =   [a] Додати  [d] Видалити  [↑↓] Вибрати крок  [Tab] Поля  [Enter] Далі  [Esc] Назад
tui-workflows-hints-create-steps-text =   [Tab/Shift-Tab] Поля  [↑↓] Вибрати крок  [Enter] Далі  [Esc] Назад
tui-workflows-hints-create-steps-select =   [Space/←→] Змінити  [Tab/Shift-Tab] Поля  [↑↓] Вибрати крок  [Enter] Далі  [Esc] Назад
tui-workflows-title-run-input = Запуск: { $name }
tui-workflows-label-run-input =   Вхідні дані (JSON або текст):
tui-workflows-placeholder-run-input = введіть вхідні дані воркфлоу...
tui-workflows-param-required = { $name } є обов'язковим
tui-workflows-params-none = Цей воркфлоу не оголошує параметрів - вхідні дані надсилаються як вільний текст.
tui-workflows-params-failed = Не вдалося завантажити оголошені параметри - вхідні дані надсилаються як вільний текст.
tui-workflows-hints-run-input =   [Enter] Запуск  [Tab/↑↓] Поля  [Esc] Скасувати
tui-workflows-title-run-result = Результат виконання воркфлоу
tui-workflows-running = Виконання воркфлоу...
tui-workflows-result-complete = Виконано
tui-workflows-result-empty = Немає результату.
tui-workflows-hints-run-result =   [Enter/Esc] Назад

# --- Triggers screen ---
tui-triggers-title-screen = Тригери
tui-triggers-header-agent = Агент
tui-triggers-header-pattern = Паттерн
tui-triggers-header-fires = Запуски
tui-triggers-header-status = Статус
tui-triggers-loading = Завантаження тригерів...
tui-triggers-empty-state = Немає налаштованих тригерів. Створіть новий за допомогою [n].
tui-triggers-status-active = ● Активний
tui-triggers-status-off = ○ Вимкнений
tui-triggers-create-new-option =   + Створити новий тригер
tui-triggers-hints-list =   [↑↓] Навігація  [Enter] Створити  [d] Видалити  [r] Оновити
tui-triggers-title-create = Створити новий тригер
tui-triggers-create-step =   Крок { $current } з { $total }
tui-triggers-label-agent-id = ID агента:
tui-triggers-placeholder-agent-id = agent-uuid
tui-triggers-label-pattern-picker =   Виберіть тип паттерна:
tui-triggers-prompt-param = Параметр паттерна для { $type }:
tui-triggers-placeholder-pattern-param = наприклад, .*error.*
tui-triggers-label-prompt = Шаблон промпту:
tui-triggers-placeholder-prompt = Обробити це: {"{"}event{"}"}
tui-triggers-label-max-fires = Макс. запусків (0 = безлімітно):
tui-triggers-placeholder-max-fires = 0
tui-triggers-review-agent =   Агент:   
tui-triggers-review-pattern =   Паттерн: 
tui-triggers-review-prompt =   Промпт:  
tui-triggers-review-max =   Макс:     
tui-triggers-review-unlimited = безлімітно
tui-triggers-review-confirm = Натисніть Enter, щоб створити цей тригер.
tui-triggers-hints-create-submit =   [Enter] Створити  [Esc] Назад
tui-triggers-hints-create-select =   [↑↓] Навігація  [Enter] Обрати  [Esc] Назад
tui-triggers-hints-create-next =   [Enter] Далі  [Esc] Назад

tui-triggers-type-lifecycle-name = Lifecycle
tui-triggers-type-lifecycle-desc = Події життєвого циклу агента (start, stop, error)
tui-triggers-type-agentspawned-name = AgentSpawned
tui-triggers-type-agentspawned-desc = Спрацьовує при створенні нового агента
tui-triggers-type-contentmatch-name = ContentMatch
tui-triggers-type-contentmatch-desc = Збіг за вмістом повідомлення (regex)
tui-triggers-type-schedule-name = Schedule
tui-triggers-type-schedule-desc = Тригер розкладу типу cron
tui-triggers-type-webhook-name = Webhook
tui-triggers-type-webhook-desc = Тригер HTTP-вебхука
tui-triggers-type-channelmessage-name = ChannelMessage
tui-triggers-type-channelmessage-desc = Повідомлення, отримане в каналі

# --- Memory screen ---
tui-memory-title-screen = Пам'ять
tui-memory-config-remembering = Що запам'ятовується
tui-memory-config-auto-memorize = Запам'ятовувати автоматично
tui-memory-config-auto-retrieve = Пригадувати автоматично
tui-memory-config-extraction-model = Модель, що пише спогади
tui-memory-config-inherited = (успадковано від типової моделі системи)
tui-memory-config-pending = очікує збереження
tui-memory-config-restart-required = збережено — потрібен перезапуск, щоб застосувати
tui-memory-config-searching = Як шукаються спогади
tui-memory-config-embedding-provider = Провайдер пошуку
tui-memory-config-embedding-model = Модель пошуку
tui-memory-config-on = увімк.
tui-memory-config-off = вимк.
tui-memory-config-loading = Читання конфігурації...
tui-memory-config-saving = Збереження...
tui-memory-config-saved = Збережено
tui-memory-config-save-failed = Помилка збереження: { $error }
tui-memory-config-unsaved = Незбережені зміни — натисніть s щоб зберегти, Esc щоб скасувати
tui-memory-config-save-partial = Збережено на диск, але оновлення на льоту не вдалося — потрібен перезапуск
tui-memory-config-hint =   j/k вибір · space/Enter перемкнути або редагувати · s зберегти · r оновити · Esc назад
tui-memory-label-select-agent =   Виберіть агента для перегляду його пам'яті:
tui-memory-header-agent-name = Ім'я агента
tui-memory-header-id = ID
tui-memory-loading-agents = Завантаження агентів...
tui-memory-empty-agents = Немає записів пам'яті. Агенти зберігають дані тут автоматично.
tui-memory-hints-agent-select =   ↑↓ Навігація  Enter Перегляд KV  r Оновити
tui-memory-pairs-count =
    { $count ->
        [one]   │ { $count } пара
        [few]   │ { $count } пари
       *[other]   │ { $count } пар
    }
tui-memory-header-key = Ключ
tui-memory-header-value = Значення
tui-memory-loading = Завантаження...
tui-memory-empty-kv = Немає пар ключ-значення. Натисніть a, щоб додати.
tui-memory-confirm-delete =   Видалити цей ключ? [y] Так  [any] Скасувати
tui-memory-hints-kv-browser =   ↑↓ Навігація  a Додати  e Редагувати  d Видалити  Esc Назад  r Оновити
tui-memory-title-add = ┼ Додати пару ключ-значення
tui-memory-title-edit = ✎ Редагувати значення
tui-memory-field-key = Ключ:
tui-memory-placeholder-key = введіть ключ...
tui-memory-field-value = Значення:
tui-memory-placeholder-value = введіть значення...
tui-memory-hints-edit =   Tab Перемкнути поле  Enter Зберегти  Esc Скасувати

# --- Extensions screen ---
tui-extensions-title-screen = Екстеншени
tui-extensions-tab-browse = 1 Огляд
tui-extensions-tab-installed = 2 Встановлені
tui-extensions-tab-health = 3 Здоров'я
tui-extensions-status-ready = Готовий
tui-extensions-status-setup = Налаштування
tui-extensions-status-error = Помилка
tui-extensions-status-off = Вимкнено
tui-extensions-status-installed = Встановлено
tui-extensions-status-available = Доступно
tui-extensions-header-name = Назва
tui-extensions-header-category = Категорія
tui-extensions-header-status = Статус
tui-extensions-header-desc = Опис
tui-extensions-header-id = ID
tui-extensions-header-server = Сервер
tui-extensions-header-tools = Інструменти
tui-extensions-header-connected = Підключено
tui-extensions-header-fails = Збої
tui-extensions-header-last-error = Остання помилка
tui-extensions-loading = Завантаження MCP-серверів...
tui-extensions-empty = Немає встановлених екстеншенів. Перегляньте маркетплейс за допомогою [b].
tui-extensions-remove-confirm =   Натисніть y для підтвердження видалення, будь-яку іншу клавішу для скасування
tui-extensions-hints-search =   Введіть запит для пошуку • Esc скасувати • Enter підтвердити
tui-extensions-hints-browse =   j/k навігація • Enter встановити • / пошук • r оновити
tui-extensions-hints-installed =   j/k навігація • d видалити • r оновити
tui-extensions-hints-health =   j/k навігація • r/Enter перепідключити • автопідключення активне

# --- Skills screen ---
tui-skills-title-screen = Скіли
tui-skills-tab-installed = 1 Встановлені
tui-skills-tab-clawhub = 2 ClawHub
tui-skills-tab-mcp = 3 MCP-сервери
tui-skills-header-name = Назва
tui-skills-header-runtime = Рантайм
tui-skills-header-source = Джерело
tui-skills-header-desc = Опис
tui-skills-header-downloads = Завантаження
tui-skills-header-server = Сервер
tui-skills-header-status = Статус
tui-skills-header-tools = Інструменти
tui-skills-loading = Завантаження скілів...
tui-skills-empty = Немає встановлених скілів. Перегляньте ClawHub, щоб знайти скіли.
tui-skills-uninstall-confirm =   Видалити цей скіл? [y] Так  [any] Скасувати
tui-skills-hints-installed =   [↑↓] Навігація  [u] Видалити  [r] Оновити
tui-skills-sort =   Сортування: { $sort }
tui-skills-sort-trending = трендові
tui-skills-sort-popular = популярні
tui-skills-sort-recent = нові
tui-skills-searching = Пошук у ClawHub...
tui-skills-empty-clawhub = Немає результатів. Натисніть [/] для пошуку або [s] для зміни сортування.
tui-skills-hints-clawhub =   [↑↓] Навігація  [i] Встановити  [/] Пошук  [s] Сортування  [r] Оновити
tui-skills-loading-mcp = Завантаження MCP-серверів...
tui-skills-empty-mcp = Немає налаштованих MCP-серверів. Додайте сервери в config.toml.
tui-skills-hints-mcp =   [↑↓] Навігація  [r] Оновити
tui-skills-mcp-status-connected = Підключено
tui-skills-mcp-status-disconnected = Відключено
tui-skills-mcp-tools-count = Інструментів: { $count }

# --- Setup Wizard screen ---
tui-wizard-title = Налаштування
tui-wizard-step-1 = Крок 1 з 3
tui-wizard-step-2 = Крок 2 з 3
tui-wizard-step-3 = Крок 3 з 3
tui-wizard-step-saving = Збереження...
tui-wizard-step-complete = Завершено
tui-wizard-prompt-provider = Виберіть провайдера LLM:
tui-wizard-hint-cli-detected = Виявлено CLI
tui-wizard-hint-no-key-needed = API-ключ не потрібен
tui-wizard-hint-local-no-key = локально, ключ не потрібен
tui-wizard-hint-env-detected = Виявлено { $env }
tui-wizard-hint-env-required = потрібно { $env }
tui-wizard-hints-provider =     [↑↓] Навігація  [Enter] Вибрати  [Esc] Скасувати
tui-wizard-prompt-api-key = Введіть ваш API-ключ для { $provider }:
tui-wizard-hint-env-alternative = Або встановіть змінну оточення { $env }
tui-wizard-hints-confirm-back =     [Enter] Підтвердити  [Esc] Назад
tui-wizard-prompt-model-name = Назва моделі:
tui-wizard-hint-model-default = за замовчуванням: { $model }
tui-wizard-status-no-provider = Не вибрано провайдера
tui-wizard-status-no-home = Не вдалося визначити домашню директорію
tui-wizard-status-saved = Конфігурацію збережено — { $provider } / { $model }
tui-wizard-status-save-fail = Не вдалося зберегти конфігурацію: { $error }
tui-wizard-status-continuing = Продовження...
tui-event-manifest-history-fetch-failed = Не вдалося завантажити історію конфігурації агента
tui-event-model-params-fetch-failed = Не вдалося завантажити параметри моделі агента
tui-event-model-params-update-failed = Не вдалося зберегти параметри моделі
tui-event-model-params-daemon-only = Параметри моделі редагуються через демон; запустіть його та підключіться знову.
tui-mod-agent-model-params-updated = Параметри моделі оновлено для агента { $id }.
tui-agents-param-temperature = Температура
tui-agents-param-temperature-hint = temperature — наскільки модель варіює формулювання. Менше — стабільніше.
tui-agents-param-top-p = Top-p
tui-agents-param-top-p-hint = top_p — nucleus sampling. Зазвичай залишають успадкованим.
tui-agents-param-frequency-penalty = Штраф за частоту
tui-agents-param-frequency-penalty-hint = frequency_penalty — стримує повторення тих самих слів.
tui-agents-param-presence-penalty = Штраф за присутність
tui-agents-param-presence-penalty-hint = presence_penalty — стримує повернення до тих самих тем.
tui-agents-param-top-k = Top-K
tui-agents-param-top-k-hint = top_k — враховувати лише K найімовірніших токенів. Лише Anthropic, Gemini, Ollama, OpenRouter і локальні сервери.
tui-agents-param-min-p = Мінімальна ймовірність
tui-agents-param-min-p-hint = min_p — відкидає токени, значно менш імовірні за найкращий. Лише Ollama, vLLM, llama.cpp і OpenRouter.
tui-agents-param-repeat-penalty = Штраф за повторення
tui-agents-param-repeat-penalty-hint = repeat_penalty — стримує нещодавно повторені токени; 1.0 вимикає. Лише Ollama, OpenRouter і локальні сервери.
tui-agents-param-max-tokens = Довжина відповіді
tui-agents-param-max-tokens-hint = max_tokens — яку довжину відповіді просить цей агент. Ваше значення має перевагу над моделлю.
tui-agents-param-context-window = Вікно контексту
tui-agents-param-context-window-hint = context_window — скільки цей endpoint може прочитати. Це ліміт, а не налаштування.
tui-agents-param-max-output-tokens = Ліміт виводу
tui-agents-param-max-output-tokens-hint = max_output_tokens — власний ліміт виводу endpoint. Це ліміт, а не налаштування.
tui-agents-param-not-a-number = { $field } має бути числом
tui-agents-param-not-whole = { $field } має бути цілим числом більшим за 0
tui-agents-param-out-of-range = { $field } має бути між { $min } та { $max }
agent-set-invalid-integer = { $field } має бути додатним цілим числом, отримано '{ $value }'
agent-set-invalid-decimal = { $field } має бути десятковим числом, отримано '{ $value }'
agent-set-limit-warning = попередження: { $message }

# ── Групи користувачів (#7745) ──────────────────────────────────────────────
group-none = Груп не налаштовано.
group-section-detail = Група
group-label-name = Назва
group-label-description = Опис
group-label-roles = Ролі
group-label-members = Учасники
group-label-groups = Групи
group-label-unregistered = Незареєстровані учасники
group-header-members = УЧАСНИКИ
group-header-roles = РОЛІ
group-header-description = ОПИС
group-created = Групу { $name } створено.
group-create-failed = Не вдалося створити групу: { $error }
group-deleted = Групу { $name } видалено.
group-delete-failed = Не вдалося видалити групу: { $error }
group-show-failed = Не вдалося прочитати групу: { $error }
group-member-added = { $user } додано до { $group }.
group-member-removed = { $user } вилучено з { $group }.
group-member-failed = Не вдалося змінити склад групи: { $error }
group-user-none = { $user } не належить до жодної групи.
tui-tab-groups = Групи
tui-groups-title = Групи
tui-groups-count = груп: { $count }
tui-groups-header-name = НАЗВА
tui-groups-header-members = УЧАСНИКИ
tui-groups-header-roles = РОЛІ
tui-groups-header-description = ОПИС
tui-groups-loading = Завантаження груп…
tui-groups-empty = Груп не налаштовано. Створіть за допомогою `librefang group create <name>`.
tui-groups-hints = ↑/↓ навігація · r оновити

tui-goals-judge-label = { "  " }Суддя цілі:{ " " }
tui-goals-phase-label = { "  " }Фаза запуску:{ " " }
# purge command
purge-failed-config = Очищення перервано: не вдалося завантажити конфігурацію, тому невідомо, яку інсталяцію очищати: { $error }
purge-database-line = База даних: { $path }
purge-home-line = Домашній каталог (завдання cron, тригери подій, шаблони типів агентів, робочі простори): { $path }
purge-failed-no-database = Не вдалося очистити: немає бази даних за шляхом { $path }
purge-failed-open-database = Не вдалося очистити: відкриття бази даних: { $error }
purge-nothing-to-purge = Нічого очищати: '{ $agent }' не залишив слідів у цій інсталяції.
purge-purged-header = Очищено '{ $agent }':
purge-removed-roster-entry =   - запис у реєстрі, сесії, спогади та рядки KV
purge-removed-orphaned-data =   - осиротілі сесії, спогади та рядки KV (запис у реєстрі вже зник)
purge-removed-identity-record =   - запис канонічного UUID у agent_identities.toml
purge-removed-workspace =   - каталог робочого простору
purge-workspace-unresolved =   - ПРИМІТКА: не вдалося визначити каталог робочого простору. Маніфест цього агента не зберігся, тому власний шлях робочого простору знайти неможливо; перевірте каталог робочих просторів самостійно.
purge-workspace-shared =   - ПРИМІТКА: каталог робочого простору залишено без змін. Він відповідає самому кореню робочих просторів або каталогу, на який також посилається маніфест іншого зареєстрованого агента — видалення знищило б більше, ніж дані цього агента; перевірте каталог робочих просторів самостійно.
purge-removed-agent-type =   - шаблон типу агента
purge-removed-avatar =   - зображення аватара
purge-removed-cron-jobs =   - завдання cron
purge-removed-trigger-jobs =   - тригери подій
purge-removed-channel-bindings =   - прив'язки маршрутизації каналів/бесід
purge-other-orphans-present =   - ПРИМІТКА: у цій інсталяції є осиротілі записи під ідентифікатором, який не вдалося прив'язати до жодного імені (найімовірніше, дочірній або ефемерний агент, чий запис у реєстрі вже зник); їх залишено без змін.
purge-failure-line =   - НЕ ВДАЛОСЯ: { $error }
purge-confirm-header = Зараз буде остаточно видалено '{ $agent }':
purge-confirm-warning = Це незворотно.
purge-dry-run-header = Пробний запуск — буде очищено '{ $agent }' (відкриття бази даних все ще може застосувати відкладені міграції схеми та переіндексувати пошук, навіть якщо нічого не видаляється):
purge-failed-daemon-running = Очищення перервано: демон запущено на { $url } і утримує дані цієї інсталяції. Спочатку зупиніть його, або передайте --force, якщо ви впевнені.

# --- Goals screen (TUI) ---
tui-goals-title = ⌖ Цілі
tui-goals-count = Цілей: { $count }
tui-goals-filter = фільтр: { $query }
tui-goals-loading = Завантаження цілей...
tui-goals-empty = Цілей ще немає. Натисніть [n], щоб створити.
tui-goals-hints = [↑↓] Навігація  [Enter] Деталі  [n] Нова  [s] Запуск/зупинка  [p] Пауза/відновлення  [d] Видалити  [/] Пошук  [r] Оновити
tui-goals-confirm-delete = Видалити цю ціль? [y] підтвердити  [будь-яка інша клавіша] скасувати
tui-goals-none-selected = Ціль не вибрано.
tui-goals-agent-none = не призначено
tui-goals-label-status = Статус:
tui-goals-label-description = Опис:
tui-goals-label-agent = Агент:
tui-goals-label-progress = Прогрес:
tui-goals-label-phase = Фаза запуску:
tui-goals-label-iteration = Ітерація:
tui-goals-label-title = Назва:
tui-goals-label-loop-engineering = Інженерія циклу:
tui-goals-label-verifier = Агент-перевіряч:
tui-goals-label-evaluator = Модель-оцінювач:
tui-goals-label-verify-rounds = Раунди перевірки:
tui-goals-loop-engineering-on = увімкнено
tui-goals-loop-engineering-off = вимкнено
tui-goals-verifier-none = немає
tui-goals-evaluator-none = немає, вирішує власна позначка агента
tui-goals-hint-stop = [s] спинити
tui-goals-hint-start = [s] почати
tui-goals-hint-rounds = [+/-] Раунди (verify_max_retries)
tui-goals-detail-hints = [q/Esc] Закрити { $run_hint } [r] Оновити
tui-goals-verify-rounds-default = за замовчуванням
tui-goals-verify-rounds-next = { $current } (далі: { $next })
tui-goals-new-title = Нова ціль
tui-goals-step = крок { $n }/{ $total }
tui-goals-title-hint = Коротка назва цілі, наприклад "Виправити тайм-аут входу".
tui-goals-description-hint = Що має зробити агент. Це стає його промптом.
tui-goals-agent-hint = Ім'я або UUID агента, який виконуватиме ціль. Обов'язково — ціль без агента не запуститься.
tui-goals-loop-engineering-hint = Кожна ітерація проходить вердикт другого агента замість власної заяви агента про завершення. Вимкнено — це точно звичайний цикл цілі. [space] перемикає, [y]/[n] задають значення. Поле: loop_engineering.
tui-goals-verifier-hint = UUID агента, який оцінює роботу. Порожнє поле означає відсутність перевірки. Агент не оцінює власну роботу. Поле: verify_agent_id.
tui-goals-evaluator-hint = Модель, яка судить про досягнення цілі незалежно від позначки GOAL_DONE агента. Підійде невелика дешева модель. Порожнє поле — покладатися лише на позначку. Поле: evaluator_model.
tui-goals-nav-next = [Enter] Далі  [Esc] Назад
tui-goals-nav-submit = [Enter] Створити  [Esc] Назад
tui-goals-create-incomplete = Потрібні і назва, і агент.
tui-goals-label-tick = Інтервал ітерацій:
tui-goals-tick-hint = Скільки секунд раннер чекає між ітераціями циклу (tick_interval_secs). Залиште порожнім, щоб узяти типове значення { $default }. Допустимий діапазон { $min }–{ $max }.
tui-goals-tick-value = { $secs } с
tui-goals-tick-default = { $secs } с (типово)
tui-goals-tick-out-of-range = Інтервал ітерацій має бути від { $min } до { $max } секунд.
tui-goals-phase-actv = ● АКТВ
tui-goals-phase-done = ○ ГОТОВО
tui-goals-phase-canc = ○ СКАС
tui-goals-phase-fail = ● ПОМИЛКА
tui-goals-phase-pend = ○ ОЧІК
tui-goals-phase-paused = ⏸ ПАУЗ
tui-goals-phase-rate-limited = ⚡ ЛІМІТ
tui-goals-phase-max-iterations = ⏱ МАКС
tui-goals-run-running = виконується
tui-goals-run-paused = призупинено
tui-goals-run-finished = завершено
tui-goals-run-max-iterations = досягнуто ліміт ітерацій
tui-goals-run-rate-limited = зупинено через ліміт запитів
tui-goals-run-stopped = зупинено оператором
tui-goal-created = Ціль створено: { $id }
tui-goal-deleted = Ціль видалено: { $id }
tui-goal-run-started = Запуск розпочато: { $id }
tui-goal-run-stopped = Запуск зупинено: { $id }
tui-goal-run-paused = Запуск призупинено: { $id }
tui-goal-run-resumed = Запуск відновлено: { $id }
tui-goal-create-failed = Не вдалося створити ціль.
tui-goal-create-error = Не вдалося створити ціль: { $error }
tui-goal-delete-failed = Не вдалося видалити ціль.
tui-goal-start-failed = Не вдалося почати запуск.
tui-goal-start-error = Не вдалося почати запуск: { $error }
tui-goal-stop-failed = Не вдалося зупинити запуск.
tui-goal-pause-failed = Не вдалося призупинити запуск.
tui-goal-resume-failed = Не вдалося відновити запуск.
tui-goal-inproc-unavailable = Керування цілями недоступне в інпроцес-режимі.

# --- goal command (CLI) ---
cmd-goal-agent-required = Цілі потрібен агент, який її виконає.
cmd-goal-agent-required-fix = Передайте --agent <ім'я-або-uuid>. Виконайте `librefang agents list`, щоб побачити доступних агентів.
cmd-goal-agent-unknown = Жоден агент не відповідає '{ $agent }'.
cmd-goal-created = Ціль створено: { $id }
cmd-goal-create-error = Помилка створення цілі: { $error }
cmd-goal-start-error = Помилка запуску: { $error }
cmd-goal-watching = Спостереження за запуском. Ctrl+C зупиняє лише спостереження, сам запуск триває.
cmd-goal-progress = [{ $current }/{ $total }] { $phase } — виконано { $progress }%
cmd-goal-finished = Ціль успішно завершено.
cmd-goal-max-iterations = Ціль зупинено: досягнуто ліміт ітерацій.
cmd-goal-rate-limited = Ціль зупинено: ліміт запитів провайдера.
cmd-goal-stopped = Запуск цілі зупинено.
cmd-goal-paused = Запуск цілі призупинено.
cmd-goal-error = помилка: { $error }
cmd-goal-unknown-error = невідома помилка
cmd-goal-watch-poll-error = Не вдалося прочитати стан запуску ({ $count }/{ $max }); повторна спроба…
cmd-goal-watch-poll-gave-up = Припинено спостереження після { $count } невдалих опитувань — результат невідомий, і запуск може тривати далі.

# --- Channels screen (#8044) ---
tui-tab-channels = Канали
tui-channels-title-screen = Канали
tui-channels-header-instance = ЕКЗЕМПЛЯР
tui-channels-header-agent = АГЕНТ
tui-channels-header-status = СТАТУС
tui-channels-header-traffic = ВХ/ВИХ
tui-channels-loading = Завантаження екземплярів каналів…
tui-channels-empty-state = Немає налаштованих екземплярів каналів. Додайте через [a].
tui-channels-agent-unbound = (немає)
tui-channels-group-count = { " " }({ $count })
tui-channels-add-new-option =   + Додати екземпляр каналу
tui-channels-status-online = ● Онлайн
tui-channels-status-degraded = ◐ Погіршено
tui-channels-status-stopped = ○ Зупинено
tui-channels-status-unsupervised = ○ Не запущено
tui-channels-confirm-delete =   Видалити екземпляр каналу { $name }? [y/n]
tui-channels-hints-list =   [↑↓] Навігація  [Enter/e] Редагувати  [a] Додати  [d] Видалити  [r] Оновити  [R] Перезавантажити адаптери
tui-channels-title-picker = Виберіть адаптер, на якому працюватиме новий екземпляр
tui-channels-picker-empty = Немає доступних sidecar-адаптерів. Встановіть Python SDK та перезавантажте.
tui-channels-no-schema = немає схеми — налаштуйте вручну
tui-channels-hints-picker =   [↑↓] Навігація  [Enter] Вибрати  [Esc] Назад
tui-channels-title-create = Додати екземпляр каналу
tui-channels-title-edit = Редагувати екземпляр каналу
tui-channels-label-instance-name = Назва екземпляра
tui-channels-label-instance-name-locked = Назва екземпляра (незмінна)
tui-channels-label-agent = Типовий агент
tui-channels-placeholder-agent = (агент не привʼязаний)
tui-channels-secret-stored = (збережено — введіть заново, щоб зберегти)
tui-channels-hints-form =   [↑↓] Поле  [Space/←→] Перемкнути  [Enter] Зберегти  [Esc] Скасувати
tui-channels-error-no-adapter = Виберіть адаптер перед збереженням.
tui-channels-error-name-required = Назва екземпляра не може бути порожньою.
tui-channels-error-name-invalid = { $name } не є допустимою назвою екземпляра — використовуйте лише літери, цифри, `-`, `_` або `.`.
tui-channels-error-name-taken = Екземпляр з назвою { $name } вже існує.
tui-channels-error-name-secret-collision = { $name } та наявний { $other } зводяться до одного префікса секретів { $prefix }__, тож вони ділили б секрети одне одного. Оберіть назву, що відрізняється не лише пунктуацією.
tui-channels-error-field-required = { $label } є обовʼязковим.
tui-channels-error-secret-required = { $label } збережено, але його не можна прочитати — введіть заново, щоб зберегти.
tui-mod-channel-saved = Екземпляр каналу { $name } збережено.
tui-mod-channel-saved-restart-required = Екземпляр каналу { $name } збережено — перезапустіть демон, щоб застосувати.
tui-mod-channel-saved-shadowed = Екземпляр каналу { $name } збережено, але { $keys } задано в середовищі демона й має вищий приоритет — приберіть змінну та перезапустіть.
tui-mod-channel-deleted = Екземпляр каналу { $name } видалено.
tui-mod-channels-reloaded = Канали перезавантажено (запущено { $started }).
tui-event-channel-instances-fetch-failed = Не вдалося завантажити екземпляри каналів: { $error }
tui-event-aux-fetch-failed = Не вдалося завантажити допоміжні ланцюжки LLM
tui-event-aux-save-failed = Не вдалося зберегти допоміжний ланцюжок для { $task }
tui-event-aux-save-not-available-in-process = Редагування допоміжних ланцюжків недоступне в інпроцес-режимі
tui-event-aux-tasks-fetch-failed = Не вдалося завантажити список допоміжних завдань: { $error }
tui-event-aux-tasks-schema-missing = Схема конфігурації демона не містить списку допоміжних завдань; показано лише вже налаштовані завдання.
tui-event-channels-not-available-in-process = Керування каналами вимагає запущеного демона.
tui-event-channel-save-failed = Не вдалося зберегти екземпляр каналу { $name }: { $error }
tui-event-channel-delete-failed = Не вдалося видалити екземпляр каналу { $name }: { $error }
tui-event-channels-reload-failed = Не вдалося перезавантажити канали: { $error }

# --- TUI fetch failures that used to be silent (#8141) ---
tui-memory-config-requires-daemon = Налаштування пам'яті надходять з API демона — недоступні, коли TUI підключено в межах процесу.
tui-memory-config-fetch-failed = Не вдалося прочитати налаштування пам'яті: { $error }
tui-goals-run-requires-daemon = Стан запуску надходить з API демона — недоступний, коли TUI підключено в межах процесу.
tui-goals-run-fetch-failed = Не вдалося прочитати стан запуску для { $id }: { $error }

# config_editor.rs — загальний редактор секцій конфігурації (#8165)
tui-settings-tab-config = 6 Конфігурація
tui-settings-hints-config =   [↑↓] Навігація  [Enter] Відкрити секцію  [r] Оновити
tui-settings-hints-config-fields =   [↑↓] Навігація  [Enter] Редагувати / Перемкнути  [Esc] Назад  [r] Оновити
tui-settings-config-loading = Завантаження конфігурації…
tui-settings-config-empty = Секції конфігурації недоступні. Демон має бути запущений.
tui-settings-config-select-section = Оберіть секцію ліворуч і натисніть [Enter], щоб побачити її налаштування.
tui-settings-config-header-section = Секція
tui-settings-config-header-setting = Налаштування
tui-settings-config-header-value = Значення
tui-settings-config-unset = не задано
tui-settings-config-on = увімк
tui-settings-config-off = вимк
tui-settings-config-readonly = лише читання
tui-settings-config-readonly-msg = { $path } доступне лише для читання — змініть ~/.librefang/config.toml напряму.
tui-settings-config-complex = { $path } містить список або таблицю — змініть ~/.librefang/config.toml напряму.
tui-settings-config-invalid = Це не є коректним значенням для { $path }.
tui-settings-config-redacted = { $path } показано приховано — введіть нове значення повністю; порожній рядок тут не приймається.
tui-settings-config-prompt = Задати { $path } (порожнє значення очищає):
tui-mod-config-value-saved = Збережено { $path }
tui-mod-config-value-saved-restart = Збережено { $path } — перезапустіть демон, щоб зміни набули чинності
tui-mod-config-value-saved-reload-failed = { $path } збережено у config.toml, але перезавантаження не вдалося: { $error }
tui-event-config-schema-failed = Не вдалося завантажити схему конфігурації
tui-event-config-schema-unreadable = Демон відповів, але не вдалося прочитати схему конфігурації: { $error }
tui-event-config-failed = Не вдалося завантажити поточну конфігурацію
tui-event-config-unreadable = Демон відповів, але не вдалося прочитати поточну конфігурацію: { $error }
tui-event-config-set-failed = Не вдалося зберегти { $path }
tui-event-config-need-daemon = Редагування конфігурації потребує запущеного демона

# Model routing editor (profile-based routing)
tui-agents-title-model-routing = Маршрутизація моделей
tui-agents-label-routing-fixed = фіксований — завжди використовувати власну модель агента
tui-agents-label-routing-flexible = гнучкий — маршрутизатор обирає модель для кожного завдання
tui-agents-hint-routing-mode = [Tab] змінити режим
tui-agents-label-routing-fixed-explainer = Цей агент завжди використовує модель зі свого маніфесту. Натисніть Tab, щоб маршрутизатор обирав модель для кожного завдання.
tui-agents-label-routing-stable-inert = Ядро працює в стабільному режимі: маршрутизатор не працює, і цей агент використовує { $model }. Налаштування, збережені тут, наберуть чинності, коли ядро вийде зі стабільного режиму.
tui-agents-label-routing-stable-inert-manifest = Ядро працює в стабільному режимі: маршрутизатор не працює, і цей агент використовує модель зі свого маніфесту. Налаштування, збережені тут, наберуть чинності, коли ядро вийде зі стабільного режиму.
tui-agents-label-no-router-profiles = Немає доступних профілів моделей. Додайте їх до ~/.librefang/model_profiles.toml.
tui-agents-label-routing-any-profile = будь-який
tui-agents-hints-model-routing = [Tab] Режим  [↑↓] Навігація  [Space] Перемкнути профіль  [+/-] Бюджет витрат  [Enter] Зберегти  [Esc] Скасувати
tui-agents-model-routing-not-loaded = Налаштування маршрутизації цього агента не завантажено — зачекайте мить або, якщо запит не вдався, натисніть Esc і відкрийте редактор знову клавішею r.
tui-event-model-routing-fetch-failed = Не вдалося отримати маршрутизацію моделі
tui-event-model-routing-update-failed = Не вдалося оновити маршрутизацію моделі
tui-mod-agent-model-routing-updated = Маршрутизацію моделі оновлено для агента { $id }.

# Model routing CLI commands
agent-routing-label-mode = Режим
agent-routing-label-allowed = Дозволені профілі
agent-routing-label-budget = Бюджет витрат
agent-routing-label-default = Профіль за замовчуванням
agent-routing-any-profile = будь-який
agent-routing-no-cap = без обмежень
agent-routing-fixed-explainer = Цей агент завжди використовує модель зі свого маніфесту.
agent-routing-label-fixed = Виключення з маршрутизації
agent-routing-fixed-opt-out = зафіксовано — маршрутизатор ніколи не торкається цього агента
agent-routing-label-stable = Стабільний режим
agent-routing-stable-inert = маршрутизатор не працює; цей агент використовує { $model }, доки ядро не вийде зі стабільного режиму
agent-routing-stable-inert-manifest = маршрутизатор не працює; цей агент використовує модель зі свого маніфесту, доки ядро не вийде зі стабільного режиму
agent-routing-updated = Маршрутизацію моделі для агента { $id } встановлено на { $mode }.
agent-routing-failed = Не вдалося оновити маршрутизацію моделі: { $error }
agent-routing-profiles-header = Профілі маршрутизатора моделей (маршрутизатор: { $enabled }):
tui-agents-line-routing-mode =   Режим: { $mode }
tui-agents-line-routing-summary =   Бюджет витрат: { $budget }    Дозволені профілі: { $allowed }
tui-agents-label-routing-no-cap = без обмежень
tui-agents-label-routing-cheap = дешевий
tui-agents-label-routing-medium = середній
tui-agents-label-routing-expensive = дорогий
