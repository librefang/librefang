# --- API error messages (French) ---

# Agent errors
api-error-agent-not-found = Agent non trouvé
api-error-agent-spawn-failed = Échec de la création de l'agent
api-error-agent-invalid-id = ID d'agent non valide
api-error-agent-already-exists = L'agent existe déjà
api-error-agent-no-workspace = L’agent n’a pas d’espace de travail
api-error-agent-not-found-or-terminated = Agent introuvable ou déjà arrêté
api-error-agent-vanished = L’agent a disparu pendant la mise à jour
api-error-agent-no-agents-available = Aucun agent disponible
api-error-agent-no-target = Agent cible introuvable. Indiquez agent_id ou démarrez d’abord un agent.
api-error-agent-source-not-found = Agent source introuvable
api-error-agent-target-not-found = Agent cible introuvable
api-error-agent-execution-failed = Échec de l’exécution de l’agent : { $error }
api-error-agent-clone-spawn-failed = Échec du démarrage du clone : { $error }
api-error-agent-error = Erreur de l’agent : { $error }
api-error-agent-not-found-with-id = Agent introuvable : { $id }
api-error-agent-invalid-sort = Champ de tri « { $field } » non valide. Champs valides : { $valid }

# Message errors
api-error-message-too-large = Message trop volumineux (max. 64 Ko)
api-error-message-delivery-failed = Échec de la livraison du message : { $reason }
api-error-message-required = Un message est requis
api-error-message-missing-field = Champ « message » manquant
api-error-message-streaming-failed = Échec de l’envoi du message en continu

# Template errors
api-error-template-invalid-name = Nom de modèle non valide
api-error-template-not-found = Modèle '{ $name }' non trouvé
api-error-template-parse-failed = Échec de l'analyse du modèle : { $error }
api-error-template-required = 'manifest_toml' ou 'template' est requis
api-error-template-invalid-manifest = Manifeste de modèle non valide
api-error-template-read-failed = Échec de la lecture du modèle
api-error-template-snapshot-failed = Impossible d'enregistrer un instantané du type d'agent actuel : la restauration a été annulée et rien n'a été écrasé. Réessayez.
api-error-template-promote-no-token = Aucun jeton GitHub configuré. Connectez GitHub dans les paramètres ou définissez GITHUB_TOKEN.
api-error-template-promote-review-required = Ce modèle contient encore des données privées à supprimer avant publication. Examinez les résultats et modifiez le manifeste.
api-error-template-promote-render-failed = Impossible de rendre le manifeste assaini en TOML : { $error }
api-error-agent-type-exists = Un type d'agent nommé '{ $name }' existe déjà
api-error-agent-type-name-taken = '{ $name }' est le nom d'un agent actif ; choisissez un autre nom pour le type d'agent
api-error-agent-type-not-editable = Le type d'agent '{ $name }' provient de l'espace de travail d'un agent actif et se gère via /api/agents
api-error-registry-type-not-found = Type d'agent '{ $name }' introuvable dans le registre

# Manifest errors
api-error-manifest-too-large = Manifeste trop volumineux (max. 1 Mo)
api-error-manifest-invalid-format = Format de manifeste non valide
api-error-manifest-signature-mismatch = Le contenu du manifeste signé ne correspond pas à manifest_toml
api-error-manifest-signature-failed = Échec de la vérification de la signature du manifeste
api-error-manifest-signed-template-conflict = signed_manifest ne peut pas être combiné avec template ; signez plutôt le manifest_toml en ligne
api-error-manifest-invalid = Manifeste non valide : { $error }

# Auth errors
api-error-auth-invalid-key = Clé API non valide
api-error-auth-missing-header = En-tête Authorization: Bearer <api_key> manquant
api-error-auth-missing = La clé API de ce fournisseur n'est pas configurée

# Session errors
api-error-session-load-failed = Échec du chargement de la session
api-error-session-not-found = Session non trouvée
api-error-session-invalid-id = ID de session non valide
api-error-context-report-failed = Échec du rapport de contexte
api-error-session-no-label = Aucune session ne porte ce libellé
api-error-session-cleanup-expired-failed = Échec de la suppression des sessions expirées : { $error }
api-error-session-cleanup-excess-failed = Échec de la suppression des sessions en trop : { $error }

# Workflow errors
api-error-workflow-missing-steps = Tableau 'steps' manquant
api-error-workflow-step-needs-agent = L'étape '{ $step }' nécessite 'agent_id' ou 'agent_name'
api-error-workflow-invalid-id = ID de workflow non valide
api-error-workflow-execution-failed = Échec de l'exécution du workflow
api-error-workflow-not-found = Workflow introuvable

# Trigger errors
api-error-trigger-missing-agent-id = 'agent_id' manquant
api-error-trigger-invalid-agent-id = agent_id non valide
api-error-trigger-invalid-pattern = Modèle de déclencheur non valide
api-error-trigger-missing-pattern = 'pattern' manquant
api-error-trigger-registration-failed = Échec de l'enregistrement du déclencheur (agent non trouvé ?)
api-error-trigger-invalid-id = ID de déclencheur non valide
api-error-trigger-not-found = Déclencheur non trouvé

# Budget errors
api-error-budget-invalid-amount = Montant du budget non valide
api-error-budget-update-failed = Échec de la mise à jour du budget
api-error-budget-provide-at-least-one = Indiquez au moins une de ces valeurs : max_cost_per_hour_usd, max_cost_per_day_usd, max_cost_per_month_usd, max_llm_tokens_per_hour

# Config errors
api-error-config-parse-failed = Échec de l'analyse de la configuration : { $error }
api-error-config-write-failed = Échec de l'écriture de la configuration : { $error }
api-error-config-save-failed = Échec de l’enregistrement de la configuration : { $error }
api-error-config-remove-failed = Échec de la suppression de la configuration : { $error }
api-error-config-missing-toml = Champ « toml_content » manquant

# Profile errors
api-error-profile-not-found = Profil '{ $name }' non trouvé

# Cron errors
api-error-cron-invalid-id = ID de tâche planifiée non valide
api-error-cron-not-found = Tâche planifiée non trouvée
api-error-cron-create-failed = Échec de la création de la tâche planifiée : { $error }
api-error-cron-invalid-expression = Expression cron non valide
api-error-cron-invalid-expression-detail = Expression cron non valide. Cinq champs sont requis (minute heure jour mois jour de la semaine)
api-error-cron-missing-field = Champ « cron » manquant

# Goal errors
api-error-goal-not-found = Objectif introuvable
api-error-goal-not-found-with-id = Objectif « { $id } » introuvable
api-error-goal-missing-title = Champ « title » manquant ou vide
api-error-goal-title-too-long = Titre trop long (256 caractères maximum)
api-error-goal-description-too-long = Description trop longue (4096 caractères maximum)
api-error-goal-invalid-status = État non valide. Valeurs possibles : pending, in_progress, completed, cancelled
api-error-goal-progress-range = La progression doit être comprise entre 0 et 100
api-error-goal-parent-not-found = Objectif parent « { $id } » introuvable
api-error-goal-self-parent = Un objectif ne peut pas être son propre parent
api-error-goal-circular-parent = Référence circulaire entre objectifs parents
api-error-goal-save-failed = Échec de l’enregistrement de l’objectif : { $error }
api-error-goal-update-failed = Échec de la mise à jour de l’objectif : { $error }
api-error-goal-delete-failed = Échec de la suppression de l’objectif : { $error }
api-error-goal-load-failed = Échec du chargement des objectifs : { $error }
api-error-goal-title-empty = Le titre ne peut pas être vide
api-error-goal-status-invalid = État non valide

# Memory errors
api-error-memory-not-enabled = La mémoire proactive est désactivée
api-error-memory-not-found = Souvenir introuvable
api-error-memory-operation-failed = Échec de l’opération sur la mémoire
api-error-memory-export-failed = Échec de l’exportation de la mémoire
api-error-memory-import-failed = Échec de l’importation de la mémoire lors de l’effacement
api-error-memory-key-not-found = Clé introuvable
api-error-memory-missing-kv = Objet « kv » absent ou non valide dans le corps de la requête
api-error-memory-serialization-error = Erreur de sérialisation
api-error-memory-missing-ids = Tableau « ids » manquant

# Network / A2A errors
api-error-network-not-enabled = Le réseau pair à pair est désactivé
api-error-network-peer-not-found = Pair introuvable
api-error-network-a2a-not-found = Agent A2A « { $url } » introuvable
api-error-network-connection-failed = Échec de la connexion : { $error }
api-error-network-auth-failed = Échec de l’authentification (HTTP { $status })
api-error-network-task-post-failed = Échec de l’envoi de la tâche : { $error }
api-error-network-missing-url = Paramètre de requête « url » manquant

# Plugin errors
api-error-plugin-missing-name = Champ « name » manquant
api-error-plugin-missing-name-registry = « name » est requis pour l’installation depuis le registre
api-error-plugin-missing-path = « path » est requis pour l’installation locale
api-error-plugin-missing-url = « url » est requis pour l’installation depuis Git
api-error-plugin-invalid-source = Source non valide. Valeurs possibles : 'registry', 'local', 'git'

# Channel errors
api-error-channel-unknown = Canal inconnu
api-error-channel-missing-agent-id = Champ obligatoire « agent_id » manquant
api-error-channel-invalid-from = from_agent_id non valide
api-error-channel-invalid-to = to_agent_id non valide

# Provider errors
api-error-provider-missing-alias = Champ obligatoire « alias » manquant
api-error-provider-missing-model-id = Champ obligatoire « model_id » manquant
api-error-provider-missing-id = Champ obligatoire « id » manquant
api-error-provider-missing-key = Champ « key » manquant ou vide
api-error-provider-alias-exists = L’alias « { $alias } » existe déjà
api-error-provider-alias-not-found = Alias « { $alias } » introuvable
api-error-provider-model-not-found = Modèle « { $id } » introuvable
api-error-provider-not-found = Fournisseur « { $name } » introuvable
api-error-provider-model-exists = Le modèle « { $id } » existe déjà chez le fournisseur « { $provider } »
api-error-provider-custom-model-not-found = Modèle personnalisé « { $id } » introuvable
api-error-provider-no-key-required = Ce fournisseur ne nécessite pas de clé API
api-error-provider-key-not-configured = La clé API du fournisseur n’est pas configurée
api-error-provider-secrets-write-failed = Échec de l’écriture de secrets.env : { $error }
api-error-provider-secrets-update-failed = Échec de la mise à jour de secrets.env : { $error }
api-error-provider-invalid-url = Format d’URL non valide
api-error-provider-missing-url = Champ « url » manquant ou vide
api-error-provider-missing-base-url = Champ « base_url » manquant ou vide
api-error-provider-unknown = Fournisseur inconnu « { $name } »
api-error-provider-base-url-invalid = base_url doit commencer par http:// ou https://
api-error-provider-missing-model = Champ « model » manquant
api-error-provider-token-save-failed = Échec de l’enregistrement du jeton : { $error }
api-error-provider-unknown-poll = poll_id inconnu
api-error-provider-secret-write-failed = Échec de l’écriture du secret : { $error }

# Skill errors
api-error-skill-missing-name = Champ « name » manquant ou vide
api-error-skill-invalid-name = Le nom de la compétence ne peut contenir que des lettres, des chiffres, des traits d’union et des tirets bas
api-error-skill-not-found-source = Code source de cette compétence introuvable
api-error-skill-only-prompt = L’interface web permet uniquement de créer des compétences composées d’une simple invite
api-error-skill-name-too-long = Nom trop long (256 caractères maximum)
api-error-skill-description-too-long = Description trop longue ({ $max } caractères maximum)
api-error-skill-dir-create-failed = Échec de la création du répertoire de la compétence : { $error }
api-error-skill-toml-write-failed = Échec de l’écriture de skill.toml : { $error }
api-error-skill-install-failed = Échec de l’installation : { $error }

# Hand errors
api-error-hand-not-found = Hand introuvable : { $id }
api-error-hand-definition-not-found = Définition de la Hand introuvable
api-error-hand-instance-not-found = Instance introuvable

# MCP errors
api-error-mcp-missing-name = Champ « name » manquant
api-error-mcp-missing-transport = Champ « transport » manquant
api-error-mcp-invalid-config = Configuration du serveur MCP non valide : { $error }
api-error-mcp-not-found = Serveur MCP « { $name } » introuvable
api-error-mcp-write-failed = Échec de l’écriture de la configuration : { $error }

# Integration/Extension errors
api-error-integration-not-found = Intégration « { $id } » introuvable
api-error-integration-missing-id = Champ « id » manquant
api-error-extension-not-found = Extension « { $id } » introuvable

# System errors
api-error-system-cli-not-found = CLI introuvable dans PATH

# KV / Structured memory errors
api-error-kv-missing-fields = Objet « fields » manquant
api-error-kv-missing-value = Champ « value » manquant
api-error-kv-array-empty = Le tableau ne peut pas être vide
api-error-kv-missing-path = Champ « path » manquant

# Approval errors
api-error-approval-invalid-id = Identifiant d’approbation non valide
api-error-approval-not-found = Approbation introuvable

# Webhook errors
api-error-webhook-not-enabled = Les déclencheurs de webhook sont désactivés
api-error-webhook-invalid-id = Identifiant de webhook non valide
api-error-webhook-not-found = Webhook introuvable
api-error-webhook-missing-url = Champ « url » manquant
api-error-webhook-missing-events = Tableau « events » manquant
api-error-webhook-invalid-events = Les types d’événements doivent être des chaînes de caractères
api-error-webhook-event-types-required = Au moins un type d’événement est requis
api-error-webhook-url-unreachable = URL du webhook inaccessible : { $error }
api-error-webhook-event-publish-failed = Échec de la publication de l’événement : { $error }
api-error-webhook-invalid-url = Format d’URL de webhook non valide
api-error-webhook-agent-exec-failed = Échec de l’exécution de l’agent de webhook : { $error }
api-error-webhook-reach-failed = Échec de l’accès à l’URL du webhook : { $error }
api-error-webhook-unknown-event = Type d’événement « { $event } » inconnu. Types valides : { $valid }

# Backup errors
api-error-backup-not-found = Sauvegarde introuvable
api-error-backup-file-not-found = Fichier de sauvegarde introuvable
api-error-backup-invalid-filename = Nom de fichier de sauvegarde non valide
api-error-backup-invalid-filename-zip = Nom de fichier non valide. La sauvegarde doit être un fichier .zip
api-error-backup-missing-manifest = Le fichier manifest.json manque dans l’archive. La sauvegarde LibreFang est invalide
api-error-backup-dir-create-failed = Échec de la création du répertoire de sauvegarde : { $error }
api-error-backup-file-create-failed = Échec de la création du fichier de sauvegarde : { $error }
api-error-backup-finalize-failed = Échec de la finalisation de la sauvegarde : { $error }
api-error-backup-open-failed = Échec de l’ouverture de la sauvegarde : { $error }
api-error-backup-invalid-archive = Archive de sauvegarde non valide : { $error }
api-error-backup-delete-failed = Échec de la suppression de la sauvegarde : { $error }
api-error-backup-invalid-keep-config = « keep_config » non valide. Un booléen est requis
api-error-backup-invalid-components = « components » doit être un tableau de chaînes contenant les noms des composants
api-error-backup-empty-components = « components » ne peut pas être vide. Omettez ce champ pour restaurer tous les composants.
api-error-backup-unknown-component = Composant de sauvegarde « { $component } » inconnu. Composants valides : { $valid }

# Schedule errors
api-error-schedule-not-found = Planification introuvable
api-error-schedule-missing-cron = Champ « cron » manquant
api-error-schedule-missing-enabled = Champ « enabled » manquant
api-error-schedule-invalid-cron = Expression cron non valide
api-error-schedule-invalid-cron-detail = Expression cron non valide. Cinq champs sont requis (minute heure jour mois jour de la semaine)
api-error-schedule-save-failed = Échec de l’enregistrement de la planification : { $error }
api-error-schedule-update-failed = Échec de la mise à jour de la planification : { $error }
api-error-schedule-delete-failed = Échec de la suppression de la planification : { $error }
api-error-schedule-load-failed = Échec du chargement de la planification : { $error }

# Job errors
api-error-job-invalid-id = Identifiant de travail non valide
api-error-job-not-found = Travail introuvable
api-error-job-not-retryable = Tâche introuvable ou impossible à relancer. Elle doit être terminée ou avoir échoué.
api-error-job-disappeared-cancel = La tâche a disparu après son annulation
api-error-job-disappeared-complete = La tâche a disparu après son achèvement

# Task errors
api-error-task-not-found = Tâche introuvable
api-error-task-disappeared = La tâche a disparu
api-error-task-not-retryable = Seules les tâches terminées ou en échec peuvent être relancées
api-error-task-transition-not-allowed = L’état actuel de la tâche ne permet pas cette transition

# Pairing errors
api-error-pairing-not-enabled = L’appairage est désactivé
api-error-pairing-invalid-token = Jeton manquant ou non valide

# Binding errors
api-error-binding-out-of-range = Indice de liaison hors limites

# Command errors
api-error-command-not-found = Commande « { $name } » introuvable

# File/Upload errors
api-error-file-not-found = Fichier introuvable
api-error-file-not-in-whitelist = Le fichier ne figure pas dans la liste d’autorisation
api-error-file-too-large = Fichier trop volumineux (maximum { $max })
api-error-file-content-too-large = Contenu du fichier trop volumineux (32 Ko maximum)
api-error-file-empty-body = Le contenu du fichier est vide
api-error-file-save-failed = Échec de l’enregistrement du fichier
api-error-file-missing-filename = Champ « filename » manquant
api-error-file-missing-path = Champ « path » manquant
api-error-file-path-too-deep = Chemin trop profond (3 niveaux maximum)
api-error-file-path-traversal = Accès refusé en dehors du répertoire autorisé
api-error-file-unsupported-type = Type de contenu non pris en charge. Types autorisés : image/*, text/*, audio/*, application/pdf
api-error-file-upload-dir-failed = Échec de la création du répertoire de téléversement
api-error-file-dir-not-found = Répertoire introuvable
api-error-file-workspace-error = Erreur de chemin de l’espace de travail

# Tool errors
api-error-tool-provide-allowlist = Indiquez « tool_allowlist », « tool_blocklist » ou les deux
api-error-tool-not-found = Outil introuvable : { $name }
api-error-tool-invoke-disabled = L’appel direct d’outils est désactivé. Réglez enabled = true dans [tool_invoke] et ajoutez l’outil à « allowlist ».
api-error-tool-invoke-denied = L’outil « { $name } » ne figure pas dans « [tool_invoke] allowlist »
api-error-tool-requires-agent = L’outil « { $name } » requiert une approbation humaine et le contexte d’un agent. Appelez-le via un agent.

# Validation errors
api-error-validation-content-empty = Le contenu ne peut pas être vide
api-error-validation-name-empty = new_name ne peut pas être vide
api-error-validation-title-required = Un titre est requis
api-error-validation-avatar-url-invalid = L'URL de l'avatar doit être la route d'avatar que ce démon sert pour l'agent, ou être vide. Téléversez l'image au lieu de la lier.
api-error-validation-color-invalid = La couleur doit être un code hexadécimal commençant par '#'

# General errors
api-error-not-found = Ressource non trouvée
api-error-internal = Erreur interne du serveur
api-error-bad-request = Requête invalide : { $reason }
api-error-rate-limited = Limite de requêtes dépassée. Veuillez réessayer plus tard.

# Generic catch-all — interpolates the underlying error string verbatim.
# Used by 41+ HTTP 500 handlers as a stopgap until each route is moved to a
# typed MemoryRouteError-style helper. Without this key, every `t_args("api-error-generic", …)`
# call returns the literal key as the response body and `$error` interpolation never runs.
api-error-generic = Erreur : { $error }
api-error-agent-manifest-conflict = Manifeste obsolète : quelqu'un a enregistré cet agent après votre chargement. Rechargez et réappliquez la modification.

api-error-agent-name-empty = Le nom de l’agent est obligatoire
api-error-agent-name-too-long = Le nom de l’agent dépasse { $max } octets
api-error-agent-desc-too-long = La description de l’agent dépasse { $max } octets
api-error-agent-prompt-too-long = Le prompt de l’agent dépasse { $max } octets
api-error-agent-missing-tools = Indiquez les outils à mettre à jour
api-error-webhook-invalid-token = Jeton du webhook manquant ou incorrect
api-error-webhook-url-unsafe = URL du webhook refusée en raison de l’erreur suivante : { $error }
