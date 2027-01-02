# --- API error messages (Simplified Chinese) ---

# Agent errors
api-error-agent-not-found = 未找到智能体
api-error-agent-spawn-failed = 创建智能体失败
api-error-agent-invalid-id = 无效的智能体 ID
api-error-agent-already-exists = 智能体已存在
api-error-agent-no-workspace = 智能体没有工作区
api-error-agent-not-found-or-terminated = 未找到智能体或智能体已终止
api-error-agent-vanished = 更新期间智能体已消失
api-error-agent-no-agents-available = 没有可用的智能体
api-error-agent-no-target = 未找到目标智能体。请指定 agent_id 或先启动一个智能体。
api-error-agent-source-not-found = 未找到源智能体
api-error-agent-target-not-found = 未找到目标智能体
api-error-agent-execution-failed = 智能体执行失败：{ $error }
api-error-agent-clone-spawn-failed = 创建智能体副本失败：{ $error }
api-error-agent-error = 智能体出错：{ $error }
api-error-agent-not-found-with-id = 未找到智能体 { $id }
api-error-agent-invalid-sort = 排序字段“{ $field }”无效。有效字段为 { $valid }

# Message errors
api-error-message-too-large = 消息过大（最大 64KB）
api-error-message-delivery-failed = 消息发送失败：{ $reason }
api-error-message-required = 必须提供消息
api-error-message-missing-field = 缺少字段“message”
api-error-message-streaming-failed = 流式消息发送失败

# Template errors
api-error-template-invalid-name = 无效的模板名称
api-error-template-not-found = 未找到模板 '{ $name }'
api-error-template-parse-failed = 解析模板失败：{ $error }
api-error-template-required = 必须提供 'manifest_toml' 或 'template'
api-error-template-invalid-manifest = 无效的模板清单
api-error-template-read-failed = 读取模板失败
api-error-template-snapshot-failed = 无法保存当前智能体类型的快照，因此已取消恢复，未覆盖任何内容。请重试。
api-error-template-promote-no-token = 未配置 GitHub 令牌。请在设置中连接 GitHub，或设置 GITHUB_TOKEN。
api-error-template-promote-review-required = 该模板仍包含发布前必须移除的私密信息。请检查发现项并编辑清单。
api-error-template-promote-render-failed = 无法将清理后的清单渲染为 TOML：{ $error }
api-error-agent-type-exists = 名为 '{ $name }' 的智能体类型已存在
api-error-agent-type-name-taken = '{ $name }' 是某个运行中智能体的名称，请为智能体类型另选名称
api-error-agent-type-not-editable = 智能体类型 '{ $name }' 来自运行中智能体的工作区，请通过 /api/agents 管理
api-error-registry-type-not-found = 在注册表中未找到智能体类型 '{ $name }'

# Manifest errors
api-error-manifest-too-large = 清单文件过大（最大 1MB）
api-error-manifest-invalid-format = 无效的清单格式
api-error-manifest-signature-mismatch = 签名清单内容与 manifest_toml 不匹配
api-error-manifest-signature-failed = 清单签名验证失败
api-error-manifest-signed-template-conflict = signed_manifest 不能与 template 同时使用；请改为对内联 manifest_toml 签名
api-error-manifest-invalid = 清单无效：{ $error }

# Auth errors
api-error-auth-invalid-key = 无效的 API 密钥
api-error-auth-missing-header = 缺少 Authorization: Bearer <api_key> 请求头
api-error-auth-missing = 该供应商的 API Key 未配置

# Session errors
api-error-session-load-failed = 加载会话失败
api-error-session-not-found = 未找到会话
api-error-session-invalid-id = 无效的会话 ID
api-error-context-report-failed = 上下文报告失败
api-error-session-no-label = 未找到带有此标签的会话
api-error-session-cleanup-expired-failed = 清理过期会话失败：{ $error }
api-error-session-cleanup-excess-failed = 清理超出数量限制的会话失败：{ $error }

# Workflow errors
api-error-workflow-missing-steps = 缺少 'steps' 数组
api-error-workflow-step-needs-agent = 步骤 '{ $step }' 需要 'agent_id' 或 'agent_name'
api-error-workflow-invalid-id = 无效的工作流 ID
api-error-workflow-execution-failed = 工作流执行失败
api-error-workflow-not-found = 未找到工作流

# Trigger errors
api-error-trigger-missing-agent-id = 缺少 'agent_id'
api-error-trigger-invalid-agent-id = 无效的 agent_id
api-error-trigger-invalid-pattern = 无效的触发器模式
api-error-trigger-missing-pattern = 缺少 'pattern'
api-error-trigger-registration-failed = 触发器注册失败（智能体未找到？）
api-error-trigger-invalid-id = 无效的触发器 ID
api-error-trigger-not-found = 未找到触发器

# Budget errors
api-error-budget-invalid-amount = 无效的预算金额
api-error-budget-update-failed = 更新预算失败
api-error-budget-provide-at-least-one = 请至少提供以下一项：max_cost_per_hour_usd, max_cost_per_day_usd, max_cost_per_month_usd, max_llm_tokens_per_hour

# Config errors
api-error-config-parse-failed = 解析配置失败：{ $error }
api-error-config-write-failed = 写入配置失败：{ $error }
api-error-config-save-failed = 保存配置失败：{ $error }
api-error-config-remove-failed = 移除配置失败：{ $error }
api-error-config-missing-toml = 缺少字段“toml_content”

# Profile errors
api-error-profile-not-found = 未找到配置文件 '{ $name }'

# Cron errors
api-error-cron-invalid-id = 无效的定时任务 ID
api-error-cron-not-found = 未找到定时任务
api-error-cron-create-failed = 创建定时任务失败：{ $error }
api-error-cron-invalid-expression = cron 表达式无效
api-error-cron-invalid-expression-detail = cron 表达式无效，需要 5 个字段（分 时 日 月 星期）
api-error-cron-missing-field = 缺少字段“cron”

# Goal errors
api-error-goal-not-found = 未找到目标
api-error-goal-not-found-with-id = 未找到目标“{ $id }”
api-error-goal-missing-title = 字段“title”缺失或为空
api-error-goal-title-too-long = 标题过长（最多 256 个字符）
api-error-goal-description-too-long = 描述过长（最多 4096 个字符）
api-error-goal-invalid-status = 状态无效。可选值为 pending, in_progress, completed, cancelled
api-error-goal-progress-range = 进度必须在 0 到 100 之间
api-error-goal-parent-not-found = 未找到父目标“{ $id }”
api-error-goal-self-parent = 目标不能将自身设为父目标
api-error-goal-circular-parent = 检测到父目标循环引用
api-error-goal-save-failed = 保存目标失败：{ $error }
api-error-goal-update-failed = 更新目标失败：{ $error }
api-error-goal-delete-failed = 删除目标失败：{ $error }
api-error-goal-load-failed = 加载目标失败：{ $error }
api-error-goal-title-empty = 标题不能为空
api-error-goal-status-invalid = 状态无效

# Memory errors
api-error-memory-not-enabled = 未启用主动记忆
api-error-memory-not-found = 未找到记忆
api-error-memory-operation-failed = 记忆操作失败
api-error-memory-export-failed = 导出记忆失败
api-error-memory-import-failed = 清空时导入记忆失败
api-error-memory-key-not-found = 未找到键
api-error-memory-missing-kv = 请求体中缺少“kv”对象或该对象无效
api-error-memory-serialization-error = 序列化出错
api-error-memory-missing-ids = 缺少“ids”数组

# Network / A2A errors
api-error-network-not-enabled = 未启用对等网络
api-error-network-peer-not-found = 未找到对等节点
api-error-network-a2a-not-found = 未找到 A2A 智能体“{ $url }”
api-error-network-connection-failed = 连接失败：{ $error }
api-error-network-auth-failed = 身份验证失败（HTTP { $status }）
api-error-network-task-post-failed = 提交任务失败：{ $error }
api-error-network-missing-url = 缺少查询参数“url”

# Plugin errors
api-error-plugin-missing-name = 缺少字段“name”
api-error-plugin-missing-name-registry = 从注册表安装时缺少“name”
api-error-plugin-missing-path = 本地安装时缺少“path”
api-error-plugin-missing-url = 从 Git 安装时缺少“url”
api-error-plugin-invalid-source = 来源无效。可选值为 'registry', 'local', 'git'

# Channel errors
api-error-channel-unknown = 未知通道
api-error-channel-missing-agent-id = 缺少必填字段“agent_id”
api-error-channel-invalid-from = from_agent_id 无效
api-error-channel-invalid-to = to_agent_id 无效

# Provider errors
api-error-provider-missing-alias = 缺少必填字段“alias”
api-error-provider-missing-model-id = 缺少必填字段“model_id”
api-error-provider-missing-id = 缺少必填字段“id”
api-error-provider-missing-key = 字段“key”缺失或为空
api-error-provider-alias-exists = 别名“{ $alias }”已存在
api-error-provider-alias-not-found = 未找到别名“{ $alias }”
api-error-provider-model-not-found = 未找到模型“{ $id }”
api-error-provider-not-found = 未找到提供商“{ $name }”
api-error-provider-model-exists = 提供商“{ $provider }”中已存在模型“{ $id }”
api-error-provider-custom-model-not-found = 未找到自定义模型“{ $id }”
api-error-provider-no-key-required = 此提供商无需 API 密钥
api-error-provider-key-not-configured = 尚未配置提供商的 API 密钥
api-error-provider-secrets-write-failed = 写入 secrets.env 失败：{ $error }
api-error-provider-secrets-update-failed = 更新 secrets.env 失败：{ $error }
api-error-provider-invalid-url = URL 格式无效
api-error-provider-missing-url = 字段“url”缺失或为空
api-error-provider-missing-base-url = 字段“base_url”缺失或为空
api-error-provider-unknown = 未知提供商“{ $name }”
api-error-provider-base-url-invalid = base_url 必须以 http:// 或 https:// 开头
api-error-provider-missing-model = 缺少字段“model”
api-error-provider-token-save-failed = 保存令牌失败：{ $error }
api-error-provider-unknown-poll = 未知的 poll_id
api-error-provider-secret-write-failed = 写入密钥失败：{ $error }

# Skill errors
api-error-skill-missing-name = 字段“name”缺失或为空
api-error-skill-invalid-name = 技能名称只能包含字母、数字、连字符和下划线
api-error-skill-not-found-source = 未找到此技能的源代码
api-error-skill-only-prompt = 网页界面只能创建纯提示词技能
api-error-skill-name-too-long = 名称过长（最多 256 个字符）
api-error-skill-description-too-long = 描述过长（最多 { $max } 个字符）
api-error-skill-dir-create-failed = 创建技能目录失败：{ $error }
api-error-skill-toml-write-failed = 写入 skill.toml 失败：{ $error }
api-error-skill-install-failed = 安装失败：{ $error }

# Hand errors
api-error-hand-not-found = 未找到 Hand { $id }
api-error-hand-definition-not-found = 未找到 Hand 定义
api-error-hand-instance-not-found = 未找到实例

# MCP errors
api-error-mcp-missing-name = 缺少字段“name”
api-error-mcp-missing-transport = 缺少字段“transport”
api-error-mcp-invalid-config = MCP 服务器配置无效：{ $error }
api-error-mcp-not-found = 未找到 MCP 服务器“{ $name }”
api-error-mcp-write-failed = 写入配置失败：{ $error }

# Integration/Extension errors
api-error-integration-not-found = 未找到集成“{ $id }”
api-error-integration-missing-id = 缺少字段“id”
api-error-extension-not-found = 未找到扩展“{ $id }”

# System errors
api-error-system-cli-not-found = 在 PATH 中未找到命令行工具

# KV / Structured memory errors
api-error-kv-missing-fields = 缺少“fields”对象
api-error-kv-missing-value = 缺少字段“value”
api-error-kv-array-empty = 数组不能为空
api-error-kv-missing-path = 缺少字段“path”

# Approval errors
api-error-approval-invalid-id = 审批 ID 无效
api-error-approval-not-found = 未找到审批记录

# Webhook errors
api-error-webhook-not-enabled = 未启用 Webhook 触发器
api-error-webhook-invalid-id = Webhook ID 无效
api-error-webhook-not-found = 未找到 Webhook
api-error-webhook-missing-url = 缺少字段“url”
api-error-webhook-missing-events = 缺少“events”数组
api-error-webhook-invalid-events = 事件类型必须为字符串
api-error-webhook-event-types-required = 至少需要一种事件类型
api-error-webhook-url-unreachable = 无法访问 Webhook URL：{ $error }
api-error-webhook-event-publish-failed = 发布事件失败：{ $error }
api-error-webhook-invalid-url = Webhook URL 格式无效
api-error-webhook-agent-exec-failed = Webhook 智能体执行失败：{ $error }
api-error-webhook-reach-failed = 访问 Webhook URL 失败：{ $error }
api-error-webhook-unknown-event = 未知事件类型“{ $event }”。有效类型为 { $valid }

# Backup errors
api-error-backup-not-found = 未找到备份
api-error-backup-file-not-found = 未找到备份文件
api-error-backup-invalid-filename = 备份文件名无效
api-error-backup-invalid-filename-zip = 备份文件名无效，必须是 .zip 文件
api-error-backup-missing-manifest = 备份包缺少 manifest.json，无法识别为有效的 LibreFang 备份
api-error-backup-dir-create-failed = 创建备份目录失败：{ $error }
api-error-backup-file-create-failed = 创建备份文件失败：{ $error }
api-error-backup-finalize-failed = 完成备份失败：{ $error }
api-error-backup-open-failed = 打开备份失败：{ $error }
api-error-backup-invalid-archive = 备份包无效：{ $error }
api-error-backup-delete-failed = 删除备份失败：{ $error }
api-error-backup-invalid-keep-config = “keep_config”无效，必须为布尔值
api-error-backup-invalid-components = “components”必须是由组件名称字符串组成的数组
api-error-backup-empty-components = “components”不能为空。要恢复全部组件，请省略该字段。
api-error-backup-unknown-component = 未知备份组件“{ $component }”。有效组件为 { $valid }

# Schedule errors
api-error-schedule-not-found = 未找到调度计划
api-error-schedule-missing-cron = 缺少字段“cron”
api-error-schedule-missing-enabled = 缺少字段“enabled”
api-error-schedule-invalid-cron = cron 表达式无效
api-error-schedule-invalid-cron-detail = cron 表达式无效，需要 5 个字段（分 时 日 月 星期）
api-error-schedule-save-failed = 保存调度计划失败：{ $error }
api-error-schedule-update-failed = 更新调度计划失败：{ $error }
api-error-schedule-delete-failed = 删除调度计划失败：{ $error }
api-error-schedule-load-failed = 加载调度计划失败：{ $error }

# Job errors
api-error-job-invalid-id = 作业 ID 无效
api-error-job-not-found = 未找到作业
api-error-job-not-retryable = 未找到任务或当前无法重试。只能重试已完成或失败的任务。
api-error-job-disappeared-cancel = 任务取消后已消失
api-error-job-disappeared-complete = 任务完成后已消失

# Task errors
api-error-task-not-found = 未找到任务
api-error-task-disappeared = 任务已消失
api-error-task-not-retryable = 只能重试已完成或失败的任务
api-error-task-transition-not-allowed = 当前任务状态不允许此转换

# Pairing errors
api-error-pairing-not-enabled = 未启用配对
api-error-pairing-invalid-token = 令牌无效或缺失

# Binding errors
api-error-binding-out-of-range = 绑定索引超出范围

# Command errors
api-error-command-not-found = 未找到命令“{ $name }”

# File/Upload errors
api-error-file-not-found = 未找到文件
api-error-file-not-in-whitelist = 文件不在允许列表中
api-error-file-too-large = 文件过大（上限 { $max }）
api-error-file-content-too-large = 文件内容过大（上限 32 KB）
api-error-file-empty-body = 文件内容为空
api-error-file-save-failed = 保存文件失败
api-error-file-missing-filename = 缺少字段“filename”
api-error-file-missing-path = 缺少字段“path”
api-error-file-path-too-deep = 路径过深（最多 3 层）
api-error-file-path-traversal = 禁止路径穿越
api-error-file-unsupported-type = 不支持此内容类型。允许的类型为 image/*, text/*, audio/*, application/pdf
api-error-file-upload-dir-failed = 创建上传目录失败
api-error-file-dir-not-found = 未找到目录
api-error-file-workspace-error = 工作区路径出错

# Tool errors
api-error-tool-provide-allowlist = 请提供“tool_allowlist”和“tool_blocklist”中的至少一项
api-error-tool-not-found = 未找到工具：{ $name }
api-error-tool-invoke-disabled = 直接调用工具已禁用。请在配置中设置 '[tool_invoke] enabled = true'，并把工具名加入 'allowlist'。
api-error-tool-invoke-denied = 工具 '{ $name }' 不在 '[tool_invoke] allowlist' 白名单中
api-error-tool-requires-agent = 工具 '{ $name }' 需要人工审批，无法在无智能体上下文的情况下调用；请通过智能体发起调用

# Validation errors
api-error-validation-content-empty = 内容不能为空
api-error-validation-name-empty = new_name 不能为空
api-error-validation-title-required = 必须提供标题
api-error-validation-avatar-url-invalid = 头像 URL 必须是此守护进程为该 agent 提供的头像路由，或留空。请上传图片，而不是链接到它。
api-error-validation-color-invalid = 颜色必须是以 '#' 开头的十六进制代码

# General errors
api-error-not-found = 未找到资源
api-error-internal = 内部服务器错误
api-error-bad-request = 请求无效：{ $reason }
api-error-rate-limited = 请求频率超限，请稍后重试。

# Generic catch-all — interpolates the underlying error string verbatim.
# Used by 41+ HTTP 500 handlers as a stopgap until each route is moved to a
# typed MemoryRouteError-style helper. Without this key, every `t_args("api-error-generic", …)`
# call returns the literal key as the response body and `$error` interpolation never runs.
api-error-generic = 错误: { $error }
api-error-agent-manifest-conflict = 清单已过期：在您加载后，其他人保存了此智能体。请重新加载并再次应用您的更改。

api-error-agent-name-empty = 智能体名称不能为空
api-error-agent-name-too-long = 智能体名称超过 { $max } 字节
api-error-agent-desc-too-long = 智能体描述超过 { $max } 字节
api-error-agent-prompt-too-long = 智能体提示词超过 { $max } 字节
api-error-agent-missing-tools = 请指定要更新的工具
api-error-webhook-invalid-token = Webhook 令牌无效或缺失
api-error-webhook-url-unsafe = Webhook 地址被拒绝，原因是 { $error }
