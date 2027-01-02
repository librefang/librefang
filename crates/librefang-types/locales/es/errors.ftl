# --- API error messages (Spanish) ---

# Agent errors
api-error-agent-not-found = Agente no encontrado
api-error-agent-spawn-failed = Error al crear el agente
api-error-agent-invalid-id = ID de agente no válido
api-error-agent-already-exists = El agente ya existe
api-error-agent-no-workspace = El agente no tiene espacio de trabajo
api-error-agent-not-found-or-terminated = No se encontró el agente o ya ha terminado
api-error-agent-vanished = El agente desapareció durante la actualización
api-error-agent-no-agents-available = No hay agentes disponibles
api-error-agent-no-target = No se encontró el agente de destino. Indique agent_id o inicie un agente primero.
api-error-agent-source-not-found = No se encontró el agente de origen
api-error-agent-target-not-found = No se encontró el agente de destino
api-error-agent-execution-failed = Error al ejecutar el agente: { $error }
api-error-agent-clone-spawn-failed = Error al iniciar el clon: { $error }
api-error-agent-error = Error del agente: { $error }
api-error-agent-not-found-with-id = No se encontró el agente { $id }
api-error-agent-invalid-sort = Campo de ordenación «{ $field }» no válido. Campos válidos: { $valid }

# Message errors
api-error-message-too-large = Mensaje demasiado grande (máx. 64 KB)
api-error-message-delivery-failed = Error al enviar el mensaje: { $reason }
api-error-message-required = Se requiere un mensaje
api-error-message-missing-field = Falta el campo «message»
api-error-message-streaming-failed = Error al enviar el mensaje en streaming

# Template errors
api-error-template-invalid-name = Nombre de plantilla no válido
api-error-template-not-found = Plantilla '{ $name }' no encontrada
api-error-template-parse-failed = Error al analizar la plantilla: { $error }
api-error-template-required = Se requiere 'manifest_toml' o 'template'
api-error-template-invalid-manifest = Manifiesto de plantilla no válido
api-error-template-read-failed = Error al leer la plantilla
api-error-template-snapshot-failed = No se pudo guardar una instantánea del tipo de agente actual, así que la restauración se canceló y no se sobrescribió nada. Inténtelo de nuevo.
api-error-template-promote-no-token = No hay token de GitHub configurado. Conecte GitHub en Ajustes o defina GITHUB_TOKEN.
api-error-template-promote-review-required = Esta plantilla todavía contiene datos privados que deben eliminarse antes de publicarla. Revise los hallazgos y edite el manifiesto.
api-error-template-promote-render-failed = No se puede renderizar el manifiesto saneado como TOML: { $error }
api-error-agent-type-exists = Ya existe un tipo de agente llamado '{ $name }'
api-error-agent-type-name-taken = '{ $name }' es el nombre de un agente activo; elija otro nombre para el tipo de agente
api-error-agent-type-not-editable = El tipo de agente '{ $name }' proviene del espacio de trabajo de un agente activo y se gestiona a través de /api/agents
api-error-registry-type-not-found = Tipo de agente '{ $name }' no encontrado en el registro

# Manifest errors
api-error-manifest-too-large = Manifiesto demasiado grande (máx. 1 MB)
api-error-manifest-invalid-format = Formato de manifiesto no válido
api-error-manifest-signature-mismatch = El contenido del manifiesto firmado no coincide con manifest_toml
api-error-manifest-signature-failed = Falló la verificación de la firma del manifiesto
api-error-manifest-signed-template-conflict = signed_manifest no se puede combinar con template; firma en su lugar el manifest_toml en línea
api-error-manifest-invalid = Manifiesto no válido: { $error }

# Auth errors
api-error-auth-invalid-key = Clave API no válida
api-error-auth-missing-header = Falta el encabezado Authorization: Bearer <api_key>
api-error-auth-missing = La clave API de este proveedor no está configurada

# Session errors
api-error-session-load-failed = Error al cargar la sesión
api-error-session-not-found = Sesión no encontrada
api-error-session-invalid-id = ID de sesión no válido
api-error-context-report-failed = No se pudo generar el informe de contexto
api-error-session-no-label = No se encontró ninguna sesión con esa etiqueta
api-error-session-cleanup-expired-failed = Error al eliminar las sesiones caducadas: { $error }
api-error-session-cleanup-excess-failed = Error al eliminar las sesiones sobrantes: { $error }

# Workflow errors
api-error-workflow-missing-steps = Falta el arreglo 'steps'
api-error-workflow-step-needs-agent = El paso '{ $step }' necesita 'agent_id' o 'agent_name'
api-error-workflow-invalid-id = ID de flujo de trabajo no válido
api-error-workflow-execution-failed = Error en la ejecución del flujo de trabajo
api-error-workflow-not-found = No se encontró el flujo de trabajo

# Trigger errors
api-error-trigger-missing-agent-id = Falta 'agent_id'
api-error-trigger-invalid-agent-id = agent_id no válido
api-error-trigger-invalid-pattern = Patrón de activador no válido
api-error-trigger-missing-pattern = Falta 'pattern'
api-error-trigger-registration-failed = Error al registrar el activador (¿agente no encontrado?)
api-error-trigger-invalid-id = ID de activador no válido
api-error-trigger-not-found = Activador no encontrado

# Budget errors
api-error-budget-invalid-amount = Monto de presupuesto no válido
api-error-budget-update-failed = Error al actualizar el presupuesto
api-error-budget-provide-at-least-one = Indique al menos uno de estos valores: max_cost_per_hour_usd, max_cost_per_day_usd, max_cost_per_month_usd, max_llm_tokens_per_hour

# Config errors
api-error-config-parse-failed = Error al analizar la configuración: { $error }
api-error-config-write-failed = Error al escribir la configuración: { $error }
api-error-config-save-failed = Error al guardar la configuración: { $error }
api-error-config-remove-failed = Error al eliminar la configuración: { $error }
api-error-config-missing-toml = Falta el campo «toml_content»

# Profile errors
api-error-profile-not-found = Perfil '{ $name }' no encontrado

# Cron errors
api-error-cron-invalid-id = ID de tarea programada no válido
api-error-cron-not-found = Tarea programada no encontrada
api-error-cron-create-failed = Error al crear la tarea programada: { $error }
api-error-cron-invalid-expression = Expresión cron no válida
api-error-cron-invalid-expression-detail = Expresión cron no válida. Se necesitan cinco campos (minuto hora día mes día de la semana)
api-error-cron-missing-field = Falta el campo «cron»

# Goal errors
api-error-goal-not-found = No se encontró el objetivo
api-error-goal-not-found-with-id = No se encontró el objetivo «{ $id }»
api-error-goal-missing-title = El campo «title» falta o está vacío
api-error-goal-title-too-long = Título demasiado largo (máximo 256 caracteres)
api-error-goal-description-too-long = Descripción demasiado larga (máximo 4096 caracteres)
api-error-goal-invalid-status = Estado no válido. Valores admitidos: pending, in_progress, completed, cancelled
api-error-goal-progress-range = El progreso debe estar entre 0 y 100
api-error-goal-parent-not-found = No se encontró el objetivo superior «{ $id }»
api-error-goal-self-parent = Un objetivo no puede ser su propio padre
api-error-goal-circular-parent = Se detectó una referencia circular entre objetivos
api-error-goal-save-failed = Error al guardar el objetivo: { $error }
api-error-goal-update-failed = Error al actualizar el objetivo: { $error }
api-error-goal-delete-failed = Error al eliminar el objetivo: { $error }
api-error-goal-load-failed = Error al cargar los objetivos: { $error }
api-error-goal-title-empty = El título no puede estar vacío
api-error-goal-status-invalid = Estado no válido

# Memory errors
api-error-memory-not-enabled = La memoria proactiva está desactivada
api-error-memory-not-found = No se encontró el recuerdo
api-error-memory-operation-failed = Error en la operación de memoria
api-error-memory-export-failed = Error al exportar la memoria
api-error-memory-import-failed = Error al importar la memoria durante el borrado
api-error-memory-key-not-found = No se encontró la clave
api-error-memory-missing-kv = Falta el objeto «kv» en el cuerpo de la solicitud o no es válido
api-error-memory-serialization-error = Error de serialización
api-error-memory-missing-ids = Falta la matriz «ids»

# Network / A2A errors
api-error-network-not-enabled = La red entre pares está desactivada
api-error-network-peer-not-found = No se encontró el nodo par
api-error-network-a2a-not-found = No se encontró el agente A2A «{ $url }»
api-error-network-connection-failed = Error de conexión: { $error }
api-error-network-auth-failed = Error de autenticación (HTTP { $status })
api-error-network-task-post-failed = Error al enviar la tarea: { $error }
api-error-network-missing-url = Falta el parámetro de consulta «url»

# Plugin errors
api-error-plugin-missing-name = Falta el campo «name»
api-error-plugin-missing-name-registry = Falta «name» para instalar desde el registro
api-error-plugin-missing-path = Falta «path» para la instalación local
api-error-plugin-missing-url = Falta «url» para instalar desde Git
api-error-plugin-invalid-source = Origen no válido. Valores admitidos: 'registry', 'local', 'git'

# Channel errors
api-error-channel-unknown = Canal desconocido
api-error-channel-missing-agent-id = Falta el campo obligatorio «agent_id»
api-error-channel-invalid-from = from_agent_id no válido
api-error-channel-invalid-to = to_agent_id no válido

# Provider errors
api-error-provider-missing-alias = Falta el campo obligatorio «alias»
api-error-provider-missing-model-id = Falta el campo obligatorio «model_id»
api-error-provider-missing-id = Falta el campo obligatorio «id»
api-error-provider-missing-key = El campo «key» falta o está vacío
api-error-provider-alias-exists = El alias «{ $alias }» ya existe
api-error-provider-alias-not-found = No se encontró el alias «{ $alias }»
api-error-provider-model-not-found = No se encontró el modelo «{ $id }»
api-error-provider-not-found = No se encontró el proveedor «{ $name }»
api-error-provider-model-exists = El modelo «{ $id }» ya existe en el proveedor «{ $provider }»
api-error-provider-custom-model-not-found = No se encontró el modelo personalizado «{ $id }»
api-error-provider-no-key-required = Este proveedor no requiere una clave de API
api-error-provider-key-not-configured = La clave de API del proveedor no está configurada
api-error-provider-secrets-write-failed = Error al escribir secrets.env: { $error }
api-error-provider-secrets-update-failed = Error al actualizar secrets.env: { $error }
api-error-provider-invalid-url = Formato de URL no válido
api-error-provider-missing-url = El campo «url» falta o está vacío
api-error-provider-missing-base-url = El campo «base_url» falta o está vacío
api-error-provider-unknown = Proveedor desconocido «{ $name }»
api-error-provider-base-url-invalid = base_url debe empezar por http:// o https://
api-error-provider-missing-model = Falta el campo «model»
api-error-provider-token-save-failed = Error al guardar el token: { $error }
api-error-provider-unknown-poll = poll_id desconocido
api-error-provider-secret-write-failed = Error al escribir el secreto: { $error }

# Skill errors
api-error-skill-missing-name = El campo «name» falta o está vacío
api-error-skill-invalid-name = El nombre de la habilidad solo puede contener letras, números, guiones y guiones bajos
api-error-skill-not-found-source = No se encontró el código fuente de esta habilidad
api-error-skill-only-prompt = La interfaz web solo permite crear habilidades basadas únicamente en instrucciones
api-error-skill-name-too-long = Nombre demasiado largo (máximo 256 caracteres)
api-error-skill-description-too-long = Descripción demasiado larga (máximo { $max } caracteres)
api-error-skill-dir-create-failed = Error al crear el directorio de la habilidad: { $error }
api-error-skill-toml-write-failed = Error al escribir skill.toml: { $error }
api-error-skill-install-failed = Error de instalación: { $error }

# Hand errors
api-error-hand-not-found = No se encontró la Hand { $id }
api-error-hand-definition-not-found = No se encontró la definición de la Hand
api-error-hand-instance-not-found = No se encontró la instancia

# MCP errors
api-error-mcp-missing-name = Falta el campo «name»
api-error-mcp-missing-transport = Falta el campo «transport»
api-error-mcp-invalid-config = Configuración del servidor MCP no válida: { $error }
api-error-mcp-not-found = No se encontró el servidor MCP «{ $name }»
api-error-mcp-write-failed = Error al escribir la configuración: { $error }

# Integration/Extension errors
api-error-integration-not-found = No se encontró la integración «{ $id }»
api-error-integration-missing-id = Falta el campo «id»
api-error-extension-not-found = No se encontró la extensión «{ $id }»

# System errors
api-error-system-cli-not-found = No se encontró la CLI en PATH

# KV / Structured memory errors
api-error-kv-missing-fields = Falta el objeto «fields»
api-error-kv-missing-value = Falta el campo «value»
api-error-kv-array-empty = La matriz no puede estar vacía
api-error-kv-missing-path = Falta el campo «path»

# Approval errors
api-error-approval-invalid-id = ID de aprobación no válido
api-error-approval-not-found = No se encontró la aprobación

# Webhook errors
api-error-webhook-not-enabled = Los activadores de webhook están desactivados
api-error-webhook-invalid-id = ID de webhook no válido
api-error-webhook-not-found = No se encontró el webhook
api-error-webhook-missing-url = Falta el campo «url»
api-error-webhook-missing-events = Falta la matriz «events»
api-error-webhook-invalid-events = Los tipos de evento deben ser cadenas de texto
api-error-webhook-event-types-required = Se requiere al menos un tipo de evento
api-error-webhook-url-unreachable = La URL del webhook no es accesible: { $error }
api-error-webhook-event-publish-failed = Error al publicar el evento: { $error }
api-error-webhook-invalid-url = Formato de URL del webhook no válido
api-error-webhook-agent-exec-failed = Error al ejecutar el agente del webhook: { $error }
api-error-webhook-reach-failed = Error al acceder a la URL del webhook: { $error }
api-error-webhook-unknown-event = Tipo de evento «{ $event }» desconocido. Tipos válidos: { $valid }

# Backup errors
api-error-backup-not-found = No se encontró la copia de seguridad
api-error-backup-file-not-found = No se encontró el archivo de copia de seguridad
api-error-backup-invalid-filename = Nombre de archivo de copia de seguridad no válido
api-error-backup-invalid-filename-zip = Nombre de archivo no válido. La copia de seguridad debe ser un archivo .zip
api-error-backup-missing-manifest = Falta manifest.json en el archivo. La copia de seguridad de LibreFang no es válida
api-error-backup-dir-create-failed = Error al crear el directorio de copias de seguridad: { $error }
api-error-backup-file-create-failed = Error al crear el archivo de copia de seguridad: { $error }
api-error-backup-finalize-failed = Error al finalizar la copia de seguridad: { $error }
api-error-backup-open-failed = Error al abrir la copia de seguridad: { $error }
api-error-backup-invalid-archive = Archivo de copia de seguridad no válido: { $error }
api-error-backup-delete-failed = Error al eliminar la copia de seguridad: { $error }
api-error-backup-invalid-keep-config = «keep_config» no válido. Debe ser un valor booleano
api-error-backup-invalid-components = «components» debe ser una matriz de cadenas con los nombres de los componentes
api-error-backup-empty-components = «components» no puede estar vacío. Omita el campo para restaurar todos los componentes.
api-error-backup-unknown-component = Componente de copia de seguridad «{ $component }» desconocido. Componentes válidos: { $valid }

# Schedule errors
api-error-schedule-not-found = No se encontró la programación
api-error-schedule-missing-cron = Falta el campo «cron»
api-error-schedule-missing-enabled = Falta el campo «enabled»
api-error-schedule-invalid-cron = Expresión cron no válida
api-error-schedule-invalid-cron-detail = Expresión cron no válida. Se necesitan cinco campos (minuto hora día mes día de la semana)
api-error-schedule-save-failed = Error al guardar la programación: { $error }
api-error-schedule-update-failed = Error al actualizar la programación: { $error }
api-error-schedule-delete-failed = Error al eliminar la programación: { $error }
api-error-schedule-load-failed = Error al cargar la programación: { $error }

# Job errors
api-error-job-invalid-id = ID de trabajo no válido
api-error-job-not-found = No se encontró el trabajo
api-error-job-not-retryable = No se encontró la tarea o no se puede reintentar. Debe haber finalizado o fallado.
api-error-job-disappeared-cancel = La tarea desapareció tras cancelarla
api-error-job-disappeared-complete = La tarea desapareció tras completarse

# Task errors
api-error-task-not-found = No se encontró la tarea
api-error-task-disappeared = La tarea ha desaparecido
api-error-task-not-retryable = Solo se pueden reintentar tareas completadas o fallidas
api-error-task-transition-not-allowed = El estado actual de la tarea no permite esta transición

# Pairing errors
api-error-pairing-not-enabled = El emparejamiento está desactivado
api-error-pairing-invalid-token = El token falta o no es válido

# Binding errors
api-error-binding-out-of-range = Índice de vinculación fuera de rango

# Command errors
api-error-command-not-found = No se encontró el comando «{ $name }»

# File/Upload errors
api-error-file-not-found = No se encontró el archivo
api-error-file-not-in-whitelist = El archivo no figura en la lista de permitidos
api-error-file-too-large = Archivo demasiado grande (máximo { $max })
api-error-file-content-too-large = Contenido del archivo demasiado grande (máximo 32 KB)
api-error-file-empty-body = El contenido del archivo está vacío
api-error-file-save-failed = Error al guardar el archivo
api-error-file-missing-filename = Falta el campo «filename»
api-error-file-missing-path = Falta el campo «path»
api-error-file-path-too-deep = Ruta demasiado profunda (máximo 3 niveles)
api-error-file-path-traversal = Se denegó el acceso fuera del directorio permitido
api-error-file-unsupported-type = Tipo de contenido no admitido. Se permite: image/*, text/*, audio/*, application/pdf
api-error-file-upload-dir-failed = Error al crear el directorio de carga
api-error-file-dir-not-found = No se encontró el directorio
api-error-file-workspace-error = Error en la ruta del espacio de trabajo

# Tool errors
api-error-tool-provide-allowlist = Indique «tool_allowlist», «tool_blocklist» o ambos
api-error-tool-not-found = No se encontró la herramienta { $name }
api-error-tool-invoke-disabled = La invocación directa de herramientas está desactivada. Establezca enabled = true en [tool_invoke] y añada la herramienta a «allowlist».
api-error-tool-invoke-denied = La herramienta «{ $name }» no figura en «[tool_invoke] allowlist»
api-error-tool-requires-agent = La herramienta «{ $name }» requiere aprobación humana y el contexto de un agente. Invóquela a través de un agente.

# Validation errors
api-error-validation-content-empty = El contenido no puede estar vacío
api-error-validation-name-empty = new_name no puede estar vacío
api-error-validation-title-required = Se requiere un título
api-error-validation-avatar-url-invalid = La URL del avatar debe ser la ruta de avatar que este daemon sirve para el agente, o estar vacía. Sube la imagen en lugar de enlazarla.
api-error-validation-color-invalid = El color debe ser un código hexadecimal que empiece por '#'

# General errors
api-error-not-found = Recurso no encontrado
api-error-internal = Error interno del servidor
api-error-bad-request = Solicitud incorrecta: { $reason }
api-error-rate-limited = Límite de solicitudes excedido. Inténtelo de nuevo más tarde.

# Generic catch-all — interpolates the underlying error string verbatim.
# Used by 41+ HTTP 500 handlers as a stopgap until each route is moved to a
# typed MemoryRouteError-style helper. Without this key, every `t_args("api-error-generic", …)`
# call returns the literal key as the response body and `$error` interpolation never runs.
api-error-generic = Error: { $error }
api-error-agent-manifest-conflict = Manifiesto obsoleto: alguien guardó este agente después de que lo cargara. Recargue y vuelva a aplicar el cambio.

api-error-agent-name-empty = El nombre del agente no puede estar vacío
api-error-agent-name-too-long = El nombre del agente supera los { $max } bytes
api-error-agent-desc-too-long = La descripción del agente supera los { $max } bytes
api-error-agent-prompt-too-long = El prompt del agente supera los { $max } bytes
api-error-agent-missing-tools = Indica las herramientas que deseas actualizar
api-error-webhook-invalid-token = El token del webhook falta o no es válido
api-error-webhook-url-unsafe = Se rechazó la URL del webhook por el siguiente motivo: { $error }
