# --- API error messages (German) ---

# Agent errors
api-error-agent-not-found = Agent nicht gefunden
api-error-agent-spawn-failed = Agent konnte nicht erstellt werden
api-error-agent-invalid-id = Ungueltige Agent-ID
api-error-agent-already-exists = Agent existiert bereits
api-error-agent-no-workspace = Der Agent hat keinen Arbeitsbereich
api-error-agent-not-found-or-terminated = Agent nicht gefunden oder bereits beendet
api-error-agent-vanished = Agent während der Aktualisierung verschwunden
api-error-agent-no-agents-available = Keine Agenten verfügbar
api-error-agent-no-target = Zielagent nicht gefunden. Geben Sie agent_id an oder starten Sie zuerst einen Agenten.
api-error-agent-source-not-found = Quellagent nicht gefunden
api-error-agent-target-not-found = Zielagent nicht gefunden
api-error-agent-execution-failed = Ausführung des Agenten fehlgeschlagen: { $error }
api-error-agent-clone-spawn-failed = Starten des Klons fehlgeschlagen: { $error }
api-error-agent-error = Agentenfehler: { $error }
api-error-agent-not-found-with-id = Agent nicht gefunden: { $id }
api-error-agent-invalid-sort = Ungültiges Sortierfeld „{ $field }“. Gültige Felder: { $valid }

# Message errors
api-error-message-too-large = Nachricht zu gross (max 64KB)
api-error-message-delivery-failed = Nachrichtzustellung fehlgeschlagen: { $reason }
api-error-message-required = Nachricht erforderlich
api-error-message-missing-field = Feld „message“ fehlt
api-error-message-streaming-failed = Senden der Streaming-Nachricht fehlgeschlagen

# Template errors
api-error-template-invalid-name = Ungueltiger Vorlagenname
api-error-template-not-found = Vorlage '{ $name }' nicht gefunden
api-error-template-parse-failed = Vorlage konnte nicht analysiert werden: { $error }
api-error-template-required = 'manifest_toml' oder 'template' ist erforderlich
api-error-template-invalid-manifest = Ungueltiges Vorlagenmanifest
api-error-template-read-failed = Vorlage konnte nicht gelesen werden
api-error-template-snapshot-failed = Es konnte kein Snapshot des aktuellen Agententyps gespeichert werden, daher wurde die Wiederherstellung abgebrochen und nichts überschrieben. Bitte erneut versuchen.
api-error-template-promote-no-token = Kein GitHub-Token konfiguriert. Verbinden Sie GitHub in den Einstellungen oder setzen Sie GITHUB_TOKEN.
api-error-template-promote-review-required = Diese Vorlage enthaelt noch private Details, die vor der Veroeffentlichung entfernt werden muessen. Pruefen Sie die Befunde und bearbeiten Sie das Manifest.
api-error-template-promote-render-failed = Das bereinigte Manifest kann nicht als TOML gerendert werden: { $error }
api-error-agent-type-exists = Ein Agententyp namens '{ $name }' existiert bereits
api-error-agent-type-name-taken = '{ $name }' ist der Name eines laufenden Agenten; waehlen Sie einen anderen Namen fuer den Agententyp
api-error-agent-type-not-editable = Agententyp '{ $name }' stammt aus dem Arbeitsbereich eines laufenden Agenten und wird ueber /api/agents verwaltet
api-error-registry-type-not-found = Agententyp '{ $name }' nicht im Registry gefunden

# Manifest errors
api-error-manifest-too-large = Manifest zu gross (max 1MB)
api-error-manifest-invalid-format = Ungueltiges Manifest-Format
api-error-manifest-signature-mismatch = Signierter Manifest-Inhalt stimmt nicht mit manifest_toml ueberein
api-error-manifest-signature-failed = Manifest-Signaturpruefung fehlgeschlagen
api-error-manifest-signed-template-conflict = signed_manifest kann nicht mit template kombiniert werden; signiere stattdessen das inline manifest_toml
api-error-manifest-invalid = Ungültiges Manifest: { $error }

# Auth errors
api-error-auth-invalid-key = Ungueltiger API-Schluessel
api-error-auth-missing-header = Fehlender Authorization: Bearer <api_key> Header
api-error-auth-missing = API-Schluessel fuer diesen Anbieter nicht konfiguriert

# Session errors
api-error-session-load-failed = Sitzung konnte nicht geladen werden
api-error-session-not-found = Sitzung nicht gefunden
api-error-session-invalid-id = Ungueltige Session-ID
api-error-context-report-failed = Kontextbericht fehlgeschlagen
api-error-session-no-label = Keine Sitzung mit dieser Bezeichnung gefunden
api-error-session-cleanup-expired-failed = Löschen abgelaufener Sitzungen fehlgeschlagen: { $error }
api-error-session-cleanup-excess-failed = Löschen überzähliger Sitzungen fehlgeschlagen: { $error }

# Workflow errors
api-error-workflow-missing-steps = 'steps'-Array fehlt
api-error-workflow-step-needs-agent = Schritt '{ $step }' benoetigt 'agent_id' oder 'agent_name'
api-error-workflow-invalid-id = Ungueltige Workflow-ID
api-error-workflow-execution-failed = Workflow-Ausfuehrung fehlgeschlagen
api-error-workflow-not-found = Workflow nicht gefunden

# Trigger errors
api-error-trigger-missing-agent-id = 'agent_id' fehlt
api-error-trigger-invalid-agent-id = Ungueltige agent_id
api-error-trigger-invalid-pattern = Ungueltiges Trigger-Muster
api-error-trigger-missing-pattern = 'pattern' fehlt
api-error-trigger-registration-failed = Trigger-Registrierung fehlgeschlagen (Agent nicht gefunden?)
api-error-trigger-invalid-id = Ungueltige Trigger-ID
api-error-trigger-not-found = Trigger nicht gefunden

# Budget errors
api-error-budget-invalid-amount = Ungueltiger Budget-Betrag
api-error-budget-update-failed = Budget-Aktualisierung fehlgeschlagen
api-error-budget-provide-at-least-one = Geben Sie mindestens einen dieser Werte an: max_cost_per_hour_usd, max_cost_per_day_usd, max_cost_per_month_usd, max_llm_tokens_per_hour

# Config errors
api-error-config-parse-failed = Konfiguration konnte nicht analysiert werden: { $error }
api-error-config-write-failed = Konfiguration konnte nicht geschrieben werden: { $error }
api-error-config-save-failed = Speichern der Konfiguration fehlgeschlagen: { $error }
api-error-config-remove-failed = Entfernen der Konfiguration fehlgeschlagen: { $error }
api-error-config-missing-toml = Feld „toml_content“ fehlt

# Profile errors
api-error-profile-not-found = Profil '{ $name }' nicht gefunden

# Cron errors
api-error-cron-invalid-id = Ungueltige Cron-Job-ID
api-error-cron-not-found = Cron-Job nicht gefunden
api-error-cron-create-failed = Cron-Job konnte nicht erstellt werden: { $error }
api-error-cron-invalid-expression = Ungültiger Cron-Ausdruck
api-error-cron-invalid-expression-detail = Ungültiger Cron-Ausdruck. Fünf Felder erforderlich (Minute Stunde Tag Monat Wochentag)
api-error-cron-missing-field = Feld „cron“ fehlt

# Goal errors
api-error-goal-not-found = Ziel nicht gefunden
api-error-goal-not-found-with-id = Ziel „{ $id }“ nicht gefunden
api-error-goal-missing-title = Feld „title“ fehlt oder ist leer
api-error-goal-title-too-long = Titel zu lang (maximal 256 Zeichen)
api-error-goal-description-too-long = Beschreibung zu lang (maximal 4096 Zeichen)
api-error-goal-invalid-status = Ungültiger Status. Zulässige Werte: pending, in_progress, completed, cancelled
api-error-goal-progress-range = Der Fortschritt muss zwischen 0 und 100 liegen
api-error-goal-parent-not-found = Übergeordnetes Ziel „{ $id }“ nicht gefunden
api-error-goal-self-parent = Ein Ziel kann sich nicht selbst übergeordnet sein
api-error-goal-circular-parent = Zyklischer Verweis auf übergeordnete Ziele erkannt
api-error-goal-save-failed = Speichern des Ziels fehlgeschlagen: { $error }
api-error-goal-update-failed = Aktualisieren des Ziels fehlgeschlagen: { $error }
api-error-goal-delete-failed = Löschen des Ziels fehlgeschlagen: { $error }
api-error-goal-load-failed = Laden der Ziele fehlgeschlagen: { $error }
api-error-goal-title-empty = Der Titel darf nicht leer sein
api-error-goal-status-invalid = Ungültiger Status

# Memory errors
api-error-memory-not-enabled = Proaktiver Speicher ist deaktiviert
api-error-memory-not-found = Erinnerung nicht gefunden
api-error-memory-operation-failed = Speicheroperation fehlgeschlagen
api-error-memory-export-failed = Export des Speichers fehlgeschlagen
api-error-memory-import-failed = Import des Speichers beim Leeren fehlgeschlagen
api-error-memory-key-not-found = Schlüssel nicht gefunden
api-error-memory-missing-kv = Objekt „kv“ im Anfragetext fehlt oder ist ungültig
api-error-memory-serialization-error = Serialisierungsfehler
api-error-memory-missing-ids = Array „ids“ fehlt

# Network / A2A errors
api-error-network-not-enabled = Peer-Netzwerk ist deaktiviert
api-error-network-peer-not-found = Gegenstelle nicht gefunden
api-error-network-a2a-not-found = A2A-Agent „{ $url }“ nicht gefunden
api-error-network-connection-failed = Verbindungsaufbau fehlgeschlagen: { $error }
api-error-network-auth-failed = Authentifizierung fehlgeschlagen (HTTP { $status })
api-error-network-task-post-failed = Übermitteln der Aufgabe fehlgeschlagen: { $error }
api-error-network-missing-url = Abfrageparameter „url“ fehlt

# Plugin errors
api-error-plugin-missing-name = Feld „name“ fehlt
api-error-plugin-missing-name-registry = „name“ fehlt für die Installation aus der Registry
api-error-plugin-missing-path = „path“ fehlt für die lokale Installation
api-error-plugin-missing-url = „url“ fehlt für die Git-Installation
api-error-plugin-invalid-source = Ungültige Quelle. Zulässige Werte: 'registry', 'local', 'git'

# Channel errors
api-error-channel-unknown = Unbekannter Kanal
api-error-channel-missing-agent-id = Pflichtfeld „agent_id“ fehlt
api-error-channel-invalid-from = Ungültige from_agent_id
api-error-channel-invalid-to = Ungültige to_agent_id

# Provider errors
api-error-provider-missing-alias = Pflichtfeld „alias“ fehlt
api-error-provider-missing-model-id = Pflichtfeld „model_id“ fehlt
api-error-provider-missing-id = Pflichtfeld „id“ fehlt
api-error-provider-missing-key = Feld „key“ fehlt oder ist leer
api-error-provider-alias-exists = Alias „{ $alias }“ existiert bereits
api-error-provider-alias-not-found = Alias „{ $alias }“ nicht gefunden
api-error-provider-model-not-found = Modell „{ $id }“ nicht gefunden
api-error-provider-not-found = Anbieter „{ $name }“ nicht gefunden
api-error-provider-model-exists = Modell „{ $id }“ existiert bereits beim Anbieter „{ $provider }“
api-error-provider-custom-model-not-found = Benutzerdefiniertes Modell „{ $id }“ nicht gefunden
api-error-provider-no-key-required = Dieser Anbieter benötigt keinen API-Schlüssel
api-error-provider-key-not-configured = API-Schlüssel des Anbieters nicht konfiguriert
api-error-provider-secrets-write-failed = Schreiben von secrets.env fehlgeschlagen: { $error }
api-error-provider-secrets-update-failed = Aktualisieren von secrets.env fehlgeschlagen: { $error }
api-error-provider-invalid-url = Ungültiges URL-Format
api-error-provider-missing-url = Feld „url“ fehlt oder ist leer
api-error-provider-missing-base-url = Feld „base_url“ fehlt oder ist leer
api-error-provider-unknown = Unbekannter Anbieter „{ $name }“
api-error-provider-base-url-invalid = base_url muss mit http:// oder https:// beginnen
api-error-provider-missing-model = Feld „model“ fehlt
api-error-provider-token-save-failed = Speichern des Tokens fehlgeschlagen: { $error }
api-error-provider-unknown-poll = Unbekannte poll_id
api-error-provider-secret-write-failed = Schreiben des Geheimnisses fehlgeschlagen: { $error }

# Skill errors
api-error-skill-missing-name = Feld „name“ fehlt oder ist leer
api-error-skill-invalid-name = Der Skill-Name darf nur Buchstaben, Ziffern, Bindestriche und Unterstriche enthalten
api-error-skill-not-found-source = Quellcode für diesen Skill nicht gefunden
api-error-skill-only-prompt = Über die Weboberfläche können nur reine Prompt-Skills erstellt werden
api-error-skill-name-too-long = Name zu lang (maximal 256 Zeichen)
api-error-skill-description-too-long = Beschreibung zu lang (maximal { $max } Zeichen)
api-error-skill-dir-create-failed = Erstellen des Skill-Verzeichnisses fehlgeschlagen: { $error }
api-error-skill-toml-write-failed = Schreiben von skill.toml fehlgeschlagen: { $error }
api-error-skill-install-failed = Installation fehlgeschlagen: { $error }

# Hand errors
api-error-hand-not-found = Hand nicht gefunden: { $id }
api-error-hand-definition-not-found = Hand-Definition nicht gefunden
api-error-hand-instance-not-found = Instanz nicht gefunden

# MCP errors
api-error-mcp-missing-name = Feld „name“ fehlt
api-error-mcp-missing-transport = Feld „transport“ fehlt
api-error-mcp-invalid-config = Ungültige MCP-Serverkonfiguration: { $error }
api-error-mcp-not-found = MCP-Server „{ $name }“ nicht gefunden
api-error-mcp-write-failed = Schreiben der Konfiguration fehlgeschlagen: { $error }

# Integration/Extension errors
api-error-integration-not-found = Integration „{ $id }“ nicht gefunden
api-error-integration-missing-id = Feld „id“ fehlt
api-error-extension-not-found = Erweiterung „{ $id }“ nicht gefunden

# System errors
api-error-system-cli-not-found = CLI nicht in PATH gefunden

# KV / Structured memory errors
api-error-kv-missing-fields = Objekt „fields“ fehlt
api-error-kv-missing-value = Feld „value“ fehlt
api-error-kv-array-empty = Array darf nicht leer sein
api-error-kv-missing-path = Feld „path“ fehlt

# Approval errors
api-error-approval-invalid-id = Ungültige Genehmigungs-ID
api-error-approval-not-found = Genehmigung nicht gefunden

# Webhook errors
api-error-webhook-not-enabled = Webhook-Auslöser sind deaktiviert
api-error-webhook-invalid-id = Ungültige Webhook-ID
api-error-webhook-not-found = Webhook nicht gefunden
api-error-webhook-missing-url = Feld „url“ fehlt
api-error-webhook-missing-events = Array „events“ fehlt
api-error-webhook-invalid-events = Ereignistypen müssen Zeichenketten sein
api-error-webhook-event-types-required = Mindestens ein Ereignistyp erforderlich
api-error-webhook-url-unreachable = Webhook-URL nicht erreichbar: { $error }
api-error-webhook-event-publish-failed = Veröffentlichen des Ereignisses fehlgeschlagen: { $error }
api-error-webhook-invalid-url = Ungültiges Webhook-URL-Format
api-error-webhook-agent-exec-failed = Ausführung des Webhook-Agenten fehlgeschlagen: { $error }
api-error-webhook-reach-failed = Zugriff auf die Webhook-URL fehlgeschlagen: { $error }
api-error-webhook-unknown-event = Unbekannter Ereignistyp „{ $event }“. Gültige Typen: { $valid }

# Backup errors
api-error-backup-not-found = Sicherung nicht gefunden
api-error-backup-file-not-found = Sicherungsdatei nicht gefunden
api-error-backup-invalid-filename = Ungültiger Name der Sicherungsdatei
api-error-backup-invalid-filename-zip = Ungültiger Dateiname. Die Sicherung muss eine .zip-Datei sein
api-error-backup-missing-manifest = manifest.json fehlt im Archiv. Keine gültige LibreFang-Sicherung
api-error-backup-dir-create-failed = Erstellen des Sicherungsverzeichnisses fehlgeschlagen: { $error }
api-error-backup-file-create-failed = Erstellen der Sicherungsdatei fehlgeschlagen: { $error }
api-error-backup-finalize-failed = Abschließen der Sicherung fehlgeschlagen: { $error }
api-error-backup-open-failed = Öffnen der Sicherung fehlgeschlagen: { $error }
api-error-backup-invalid-archive = Ungültiges Sicherungsarchiv: { $error }
api-error-backup-delete-failed = Löschen der Sicherung fehlgeschlagen: { $error }
api-error-backup-invalid-keep-config = Ungültiges „keep_config“. Ein boolescher Wert ist erforderlich
api-error-backup-invalid-components = „components“ muss ein Array von Komponentennamen als Zeichenketten sein
api-error-backup-empty-components = „components“ darf nicht leer sein. Lassen Sie das Feld weg, um alle Komponenten wiederherzustellen.
api-error-backup-unknown-component = Unbekannte Sicherungskomponente „{ $component }“. Gültige Komponenten: { $valid }

# Schedule errors
api-error-schedule-not-found = Zeitplan nicht gefunden
api-error-schedule-missing-cron = Feld „cron“ fehlt
api-error-schedule-missing-enabled = Feld „enabled“ fehlt
api-error-schedule-invalid-cron = Ungültiger Cron-Ausdruck
api-error-schedule-invalid-cron-detail = Ungültiger Cron-Ausdruck. Fünf Felder erforderlich (Minute Stunde Tag Monat Wochentag)
api-error-schedule-save-failed = Speichern des Zeitplans fehlgeschlagen: { $error }
api-error-schedule-update-failed = Aktualisieren des Zeitplans fehlgeschlagen: { $error }
api-error-schedule-delete-failed = Löschen des Zeitplans fehlgeschlagen: { $error }
api-error-schedule-load-failed = Laden des Zeitplans fehlgeschlagen: { $error }

# Job errors
api-error-job-invalid-id = Ungültige Job-ID
api-error-job-not-found = Job nicht gefunden
api-error-job-not-retryable = Aufgabe nicht gefunden oder nicht wiederholbar. Nur abgeschlossene oder fehlgeschlagene Aufgaben können wiederholt werden.
api-error-job-disappeared-cancel = Aufgabe nach dem Abbruch verschwunden
api-error-job-disappeared-complete = Aufgabe nach dem Abschluss verschwunden

# Task errors
api-error-task-not-found = Aufgabe nicht gefunden
api-error-task-disappeared = Aufgabe verschwunden
api-error-task-not-retryable = Nur abgeschlossene oder fehlgeschlagene Aufgaben können wiederholt werden
api-error-task-transition-not-allowed = Dieser Statuswechsel ist im aktuellen Aufgabenstatus nicht zulässig

# Pairing errors
api-error-pairing-not-enabled = Kopplung ist deaktiviert
api-error-pairing-invalid-token = Token fehlt oder ist ungültig

# Binding errors
api-error-binding-out-of-range = Bindungsindex außerhalb des gültigen Bereichs

# Command errors
api-error-command-not-found = Befehl „{ $name }“ nicht gefunden

# File/Upload errors
api-error-file-not-found = Datei nicht gefunden
api-error-file-not-in-whitelist = Datei nicht auf der Zulassungsliste
api-error-file-too-large = Datei zu groß (maximal { $max })
api-error-file-content-too-large = Dateiinhalt zu groß (maximal 32 KB)
api-error-file-empty-body = Dateiinhalt ist leer
api-error-file-save-failed = Speichern der Datei fehlgeschlagen
api-error-file-missing-filename = Feld „filename“ fehlt
api-error-file-missing-path = Feld „path“ fehlt
api-error-file-path-too-deep = Pfad zu tief (maximal 3 Ebenen)
api-error-file-path-traversal = Verzeichniswechsel über den zulässigen Pfad hinaus verweigert
api-error-file-unsupported-type = Nicht unterstützter Inhaltstyp. Zulässig: image/*, text/*, audio/*, application/pdf
api-error-file-upload-dir-failed = Erstellen des Upload-Verzeichnisses fehlgeschlagen
api-error-file-dir-not-found = Verzeichnis nicht gefunden
api-error-file-workspace-error = Pfadfehler im Arbeitsbereich

# Tool errors
api-error-tool-provide-allowlist = Geben Sie „tool_allowlist“, „tool_blocklist“ oder beides an
api-error-tool-not-found = Werkzeug nicht gefunden: { $name }
api-error-tool-invoke-disabled = Direkte Werkzeugaufrufe sind deaktiviert. Setzen Sie unter [tool_invoke] enabled = true und fügen Sie das Werkzeug der Liste „allowlist“ hinzu.
api-error-tool-invoke-denied = Werkzeug „{ $name }“ fehlt in „[tool_invoke] allowlist“
api-error-tool-requires-agent = Werkzeug „{ $name }“ erfordert eine menschliche Genehmigung und einen Agentenkontext. Rufen Sie es über einen Agenten auf.

# Validation errors
api-error-validation-content-empty = Inhalt darf nicht leer sein
api-error-validation-name-empty = new_name darf nicht leer sein
api-error-validation-title-required = Titel erforderlich
api-error-validation-avatar-url-invalid = Die Avatar-URL muss die Avatar-Route sein, die dieser Daemon für den Agenten bereitstellt, oder leer. Lade das Bild hoch, statt es zu verlinken.
api-error-validation-color-invalid = Die Farbe muss ein Hex-Code sein, der mit '#' beginnt

# General errors
api-error-not-found = Ressource nicht gefunden
api-error-internal = Interner Serverfehler
api-error-bad-request = Ungueltige Anfrage: { $reason }
api-error-rate-limited = Anfragelimit ueberschritten. Bitte versuchen Sie es spaeter erneut.

# Generic catch-all — interpolates the underlying error string verbatim.
# Used by 41+ HTTP 500 handlers as a stopgap until each route is moved to a
# typed MemoryRouteError-style helper. Without this key, every `t_args("api-error-generic", …)`
# call returns the literal key as the response body and `$error` interpolation never runs.
api-error-generic = Fehler: { $error }
api-error-agent-manifest-conflict = Veraltetes Manifest: Dieser Agent wurde nach dem Laden von jemand anderem gespeichert. Neu laden und die Änderung erneut anwenden.

api-error-agent-name-empty = Der Agentenname darf nicht leer sein
api-error-agent-name-too-long = Der Agentenname überschreitet { $max } Byte
api-error-agent-desc-too-long = Die Agentenbeschreibung überschreitet { $max } Byte
api-error-agent-prompt-too-long = Der Agentenprompt überschreitet { $max } Byte
api-error-agent-missing-tools = Geben Sie die zu aktualisierenden Werkzeuge an
api-error-webhook-invalid-token = Das Webhook-Token fehlt oder ist ungültig
api-error-webhook-url-unsafe = Die Webhook-URL wurde abgelehnt. Grund: { $error }
