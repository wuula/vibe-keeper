//! Compile-time exhaustive user-facing text for the Desktop app and the Service.
//!
//! Simplified Chinese is the source language and the fallback; every entry also carries an English
//! translation. Callers pass the concrete [`Locale`] resolved from the workspace preference, so the
//! wording of a notification, status or approval never depends on the host's environment variables.
//!
//! Format strings keep the same positional `{}` placeholders in both languages, so a translation
//! cannot silently drop an argument.

pub use vibe_protocol::{Locale, LocalePreference};

macro_rules! messages {
    ($($(#[$meta:meta])* $name:ident => $zh:literal, $en:literal;)*) => {
        $(
            $(#[$meta])*
            #[must_use]
            pub const fn $name(locale: Locale) -> &'static str {
                match locale {
                    Locale::ZhCn => $zh,
                    Locale::EnUs => $en,
                }
            }
        )*
    };
}

/// System-notification titles and bodies produced by the Desktop attention pipeline.
pub mod notification {
    use vibe_protocol::Locale;
    messages! {
        summary_title => "Vibe Keeper · 会话通知", "Vibe Keeper · Session notifications";
        /// `{}` is the number of additional sessions that changed state.
        summary_body => "另外 {} 个会话状态变化，请打开应用查看 AI 会话。", "{} more sessions changed state. Open the app to review AI sessions.";
        reply_completed => "回复完成", "Reply completed";
        reply_failed => "回复失败", "Reply failed";
        guard_paused => "守护暂停", "Guard paused";
        unknown_session_name => "AI 会话", "AI session";
        unknown_project_path => "项目路径未知", "Project path unknown";
        no_reply_snippet => "暂无可确认的回复片段，请打开应用查看。", "No confirmed reply snippet yet. Open the app to review.";
        failed_without_reply => "本轮回复发生错误，请打开应用查看错误详情。", "This reply failed. Open the app to review the error details.";
        test_title => "Vibe Keeper · 测试通知", "Vibe Keeper · Test notification";
        test_snippet => "这是最新 AI 回复的截取示例，实际通知会显示对应会话的路径和回复。", "A sample snippet of the latest AI reply. Real notifications show the matching session path and reply.";
        test_project => "/示例项目/vibe-keeper", "/example-project/vibe-keeper";
    }
}

/// Notification channel names and attention-command errors.
pub mod attention {
    use vibe_protocol::Locale;
    messages! {
        channel_system => "系统通知", "System notifications";
        channel_dingtalk => "钉钉", "DingTalk";
        channel_wecom => "企业微信", "WeCom";
        channel_web_push => "手机网页推送", "Phone web push";
        /// Web Push test when no phone has turned on notifications yet.
        web_push_no_subscription => "还没有手机开启通知。请在 HTTPS 入口打开的手机网页中点击“开启通知”。", "No phone has turned on notifications yet. Tap “Turn on notifications” on the phone page opened from an HTTPS entry.";
        read_failed => "暂时无法读取提醒", "Cannot read attention right now";
        update_failed => "暂时无法更新提醒", "Cannot update attention right now";
        queue_clear_failed => "暂时无法清除消息队列", "Cannot clear the notification queue right now";
        settings_open_failed => "无法打开系统通知设置，请按提示手动打开。", "Cannot open the system notification settings. Open them manually.";
    }
}

/// Desktop notification delivery and permission errors.
pub mod delivery {
    use vibe_protocol::Locale;
    messages! {
        permission_unknown => "暂时无法确认系统通知权限，请处理系统授权提示后重新检查。", "Cannot confirm the system notification permission yet. Handle the system prompt, then check again.";
        delivery_unconfirmed => "系统未确认通知提交，请检查通知权限后重试。", "The system did not confirm the notification. Check the notification permission and retry.";
        channel_unconfirmed => "通知通道未确认发送成功，请检查开关、webhook 地址和网络后重试。", "The notification channel did not confirm delivery. Check the switch, webhook URL and network, then retry.";
        initialize_failed => "无法初始化 Vibe Keeper 系统通知，请检查应用安装。", "Cannot initialize Vibe Keeper system notifications. Check the app installation.";
        enable_system_first => "请先开启系统通知，等待设置保存成功后再操作。", "Turn on system notifications and wait for the setting to save before continuing.";
        unknown_channel => "未知的通知通道。", "Unknown notification channel.";
        channel_not_configured => "请先开启该通知通道并保存有效的 webhook 地址。", "Turn on this notification channel and save a valid webhook URL first.";
    }
}

/// Desktop window, project, model-config, automation and Claude-integration errors.
pub mod desktop {
    use vibe_protocol::Locale;
    messages! {
        mini_session_unavailable => "此会话已不在活动列表或来源暂时不可用，请等待刷新。", "This session is no longer active or its source is unavailable. Wait for a refresh.";
        mini_open_failed => "无法打开对应会话，来源可能已失效；请稍后重试。", "Cannot open the session; its source may have expired. Try again later.";
        window_unsupported => "此窗口不支持该操作。", "This window does not support that action.";
        mini_window_title => "Vibe Keeper · 精简小窗", "Vibe Keeper · Mini window";
        mini_create_failed => "无法创建精简小窗。", "Cannot create the mini window.";
        mini_show_failed => "无法显示精简小窗。", "Cannot show the mini window.";
        pin_failed => "置顶设置未完成。", "Could not change the always-on-top setting.";
        pin_read_failed => "无法确认置顶状态。", "Cannot confirm the always-on-top state.";
        pin_confirm_failed => "无法确认置顶状态，请重试。", "Cannot confirm the always-on-top state. Try again.";
        window_state_read_failed => "无法读取窗口状态。", "Cannot read the window state.";
        mini_summary_read_failed => "无法读取精简摘要。", "Cannot read the mini summary.";
        session_open_failed => "无法打开会话。", "Cannot open the session.";
        main_window_config_unavailable => "主窗口配置不可用。", "The main window configuration is unavailable.";
        main_window_create_failed => "无法创建主窗口。", "Cannot create the main window.";
        main_window_show_failed => "无法显示主窗口。", "Cannot show the main window.";
        navigation_read_failed => "无法读取会话跳转。", "Cannot read the session navigation.";
        navigation_confirm_failed => "无法确认会话跳转。", "Cannot confirm the session navigation.";
        main_window_only => "仅主窗口可管理项目或创建会话。", "Only the main window can manage projects or create sessions.";
        project_conflict => "项目已存在或目录列表已变化，请刷新后重试。", "The project exists or the directory list changed. Refresh and retry.";
        project_invalid => "目录无效、列表已满，或服务版本不支持；请检查绝对目录并更新客户端。", "The directory is invalid, the list is full, or the service is too old. Check the absolute path and update the client.";
        project_missing => "项目已被移除，请刷新目录列表。", "The project was removed. Refresh the directory list.";
        operation_unconfirmed => "服务未确认操作，请查询结果；不会自动重试。", "The service did not confirm the operation. Check the result; nothing is retried automatically.";
        service_unreachable => "无法连接本地服务，请核对状态；不会自动重试。", "Cannot reach the local service. Check its status; nothing is retried automatically.";
        directory_pick_failed => "无法选择目录，可直接输入绝对路径。", "Cannot open the directory picker. Type an absolute path instead.";
        config_conflict => "配置已变化，请重新读取后再保存；当前草稿已保留。", "The configuration changed. Reload before saving; your draft is kept.";
        config_missing => "配置已被移除，请刷新配置列表。", "The configuration was removed. Refresh the configuration list.";
        config_diagnostic_no_endpoint => "此配置没有可明确检查的端点，请在原生工具中核对连接。", "This configuration has no explicit endpoint to check. Verify the connection in the native tool.";
        config_diagnostic_busy => "连接检查正在进行，请稍后再试。", "Connection checks are busy. Try again shortly.";
        config_file_unreadable => "配置文件不可读取或权限不正确，请检查本机文件与客户端版本。", "The configuration file cannot be read or its permission is wrong. Check the file and the client version.";
        config_codex_invalid => "Codex 配置格式错误，请检查 TOML 语法；未覆盖已保存内容。", "The Codex configuration is invalid. Check the TOML syntax; the saved content is untouched.";
        config_claude_invalid => "Claude 配置必须是有效 JSON 对象，env 中的值必须为字符串；未覆盖已保存内容。", "The Claude configuration must be a valid JSON object and env values must be strings; the saved content is untouched.";
        config_custom_auth => "此文件使用了自定义认证，请在高级配置中编辑。", "This file uses custom authentication. Edit it in the advanced configuration.";
        config_invalid_or_full => "配置无效或数量已达上限，请检查名称、URL、model 与文件内容；当前草稿已保留。", "The configuration is invalid or the limit is reached. Check the name, URL, model and file content; your draft is kept.";
        config_unconfirmed => "服务未确认配置操作，请读取已保存内容核对；当前草稿已保留。", "The service did not confirm the configuration change. Reload the saved content; your draft is kept.";
        config_service_unreachable => "无法连接本地服务，请更新客户端或稍后读取配置核对；当前草稿已保留。", "Cannot reach the local service. Update the client or reload the configuration later; your draft is kept.";
        automation_conflict => "任务已变化或正在发送，请重新读取后操作。", "The task changed or is being sent. Reload before acting.";
        automation_target_unknown => "无法确认会话状态或精确终端目标，请检查后重新选择。", "Cannot confirm the session state or the exact terminal target. Check and reselect.";
        automation_outcome_unknown => "操作结果未确认，请刷新核对；不会自动重发。", "The result is unconfirmed. Refresh to check; nothing is resent automatically.";
        automation_unsupported => "当前服务不支持此操作，或任务配置无效；请检查配置与服务版本。", "The service does not support this action, or the task configuration is invalid. Check the configuration and service version.";
        automation_unfinished => "服务未完成自动化操作，请刷新核对状态。", "The service did not complete the automation action. Refresh to check the state.";
        automation_service_unreachable => "无法连接本地服务，请刷新核对状态。", "Cannot reach the local service. Refresh to check the state.";
        invalid_task_id => "无效任务标识", "Invalid task identifier";
        claude_settings_changed => "接入设置已变化，请重新检查后操作。", "The integration settings changed. Recheck before acting.";
        claude_directory_invalid => "配置目录无效或当前服务需要升级。", "The configuration directory is invalid or the service needs an upgrade.";
        claude_manage_failed => "暂时无法管理 Claude 接入，请重新检查状态。", "Cannot manage the Claude integration right now. Recheck the status.";
        pi_manage_failed => "暂时无法管理 pi 接入，请重新检查状态。", "Cannot manage the pi integration right now. Recheck the status.";
        agy_manage_failed => "暂时无法管理 Antigravity CLI 接入，请重新检查状态。", "Cannot manage the Antigravity CLI integration right now. Recheck the status.";
        service_incompatible => "本机服务与桌面版本不兼容，请重启本机服务", "The local service is incompatible with this desktop version. Restart the local service";
        tailscale_open_failed => "无法打开 Tailscale。", "Cannot open Tailscale.";
        authorization_expired => "授权入口已失效，请重新检查连接状态。", "The authorization link expired. Recheck the connection status.";
        authorization_open_failed => "无法打开 Tailscale 授权页面。", "Cannot open the Tailscale authorization page.";
        remote_disabled => "请先开启远程访问。", "Turn on remote access first.";
        no_access_address => "当前没有可用访问地址。", "No access address is available right now.";
        browser_open_failed => "无法打开浏览器。", "Cannot open the browser.";
        /// `{}` is the Service schema version.
        service_ok_detail => "本机服务运行正常 · schema v{}", "Local service is healthy · schema v{}";
        unknown_time => "未知时间", "Unknown time";
        terminal_input_empty => "输入内容不能为空", "Input cannot be empty";
        terminal_input_invalid => "输入内容无效或超过 16 KiB", "Input is invalid or exceeds 16 KiB";
        control_key_invalid => "控制键无效", "Invalid control key";
        terminal_input_kind_invalid => "终端输入类型无效", "Invalid terminal input type";
        conversation_message_invalid => "会话消息无效或超过 8 KiB", "The session message is invalid or exceeds 8 KiB";
        native_turn_invalid => "原生回合身份无效", "Invalid native turn identity";
        guard_identity_required => "启用守护需要 Service 已确认的窗口身份和 continuation", "Enabling the guard needs a Service-confirmed window identity and continuation";
        guard_retry_invalid => "守护重试参数无效", "Invalid guard retry parameters";
        notifications_unconfirmed => "当前 Service 未确认系统通知设置，请更新后重试。", "The current Service did not confirm the system notification setting. Update and retry.";
        channels_unconfirmed => "当前 Service 未确认消息通知通道设置，请更新后重试。", "The current Service did not confirm the notification channel settings. Update and retry.";
        settings_update_failed => "暂时无法更新通知设置", "Cannot update the notification settings right now";
        http_fallback_unsupported => "当前后台服务不支持 HTTP 备用模式，请重新启动客户端。", "The background service does not support HTTP fallback. Restart the client.";
        pairing_identity_invalid => "配对身份无效", "Invalid pairing identity";
        device_identity_invalid => "设备身份无效", "Invalid device identity";
        terminal_identity_invalid => "终端身份无效", "Invalid terminal identity";
        host_generation_invalid => "终端代次无效", "Invalid terminal generation";
        session_identity_invalid => "会话身份无效", "Invalid session identity";
        tool_kind_invalid => "工具类型无效", "Invalid tool type";
        /// `{:?}` is the protocol error code.
        service_rejected => "服务拒绝了操作：{:?}", "The service rejected the operation: {:?}";
        service_unreachable_no_retry => "无法连接本地服务；没有自动重试终端操作", "Cannot reach the local service; the terminal action was not retried automatically";
        capability_planned => "该功能将在后续产品组合任务中接入", "This capability arrives in a later product task";
        service_disconnected => "无法连接本地服务", "Cannot reach the local service";
    }
}

/// Codex/Claude interaction and approval text projected into the Web UI.
pub mod interaction {
    use vibe_protocol::Locale;
    messages! {
        question_title => "需要你的回答", "Your answer is needed";
        command_approval => "执行命令审批", "Command execution approval";
        file_change_approval => "文件修改审批", "File change approval";
        network_approval => "网络访问审批", "Network access approval";
        permission_approval => "访问权限审批", "Access permission approval";
        /// `{}` is the native tool name.
        tool_approval => "{} 权限审批", "{} permission approval";
        permission_turn => "允许本回合", "Allow for this turn";
        permission_turn_detail => "仅授予上方列出的权限", "Grants only the permissions listed above";
        permission_session => "允许本会话", "Allow this session";
        permission_session_detail => "后续回合也可使用上方权限", "Later turns can also use the permissions above";
        permission_deny => "不授予权限", "Grant no permissions";
        allow_once => "允许这一次", "Allow this time";
        deny => "拒绝", "Deny";
        cancel_action => "取消本次操作", "Cancel this action";
        rule_session => "允许并在本会话记住", "Allow and remember for this session";
        rule_session_detail => "仅当前 Claude 会话，结束后失效", "This Claude session only; it expires when the session ends";
        rule_local => "允许并保存到本地项目", "Allow and save to the local project";
        rule_local_detail => "当前项目的本地设置，后续会话继续生效", "Local setting for this project; later sessions keep it";
        rule_project => "允许并保存到项目设置", "Allow and save to project settings";
        rule_project_detail => "项目共享设置，后续会话继续生效", "Shared project setting; later sessions keep it";
        rule_user => "允许并保存到用户设置", "Allow and save to user settings";
        rule_user_detail => "当前用户的所有项目，后续会话继续生效", "All projects for this user; later sessions keep it";
        /// `{}` is the native tool name.
        whole_tool => "{}（整个工具）", "{} (entire tool)";
        /// First `{}` is the scope, second is the joined rule list.
        scope_rules => "{}（原生策略仍允许时）\n规则：{}", "{} (when the native policy still allows it)\nRules: {}";
        allow_command_rule => "允许并保存命令规则", "Allow and save the command rule";
        /// `{}` is the JSON command prefix.
        command_prefix => "此命令前缀今后将获准执行：{}", "This command prefix will be allowed from now on: {}";
        allow_network_rule => "允许并保存网络规则", "Allow and save the network rule";
        deny_network_rule => "拒绝并保存网络规则", "Deny and save the network rule";
        /// `{}` is the host name.
        host_persist => "此规则将持续应用于主机：{}", "This rule applies persistently to the host: {}";
    }
}

/// Tailscale and remote-access status text produced by the Service.
pub mod access {
    use vibe_protocol::Locale;
    messages! {
        disabled => "Tailscale 访问已关闭。", "Tailscale access is off.";
        check_stopped => "Tailscale 连接检查已停止，请重试连接。", "The Tailscale connection check stopped. Retry the connection.";
        unconfirmed => "Tailscale 连接尚未重新确认，正在检查。", "The Tailscale connection is not reconfirmed yet; checking.";
        disconnected => "Tailscale 已断开。请打开 Tailscale 并连接，连接后会自动重试 HTTPS。", "Tailscale is disconnected. Open Tailscale and connect; HTTPS retries automatically afterwards.";
        login_required => "Tailscale 尚未登录。请打开 Tailscale 完成登录，连接后会自动重试 HTTPS。", "Tailscale is not signed in. Open Tailscale and sign in; HTTPS retries automatically afterwards.";
        device_approval => "此设备尚未获准加入 Tailscale 网络，请联系网络管理员批准，随后会自动重试 HTTPS。", "This device is not approved on the Tailscale network yet. Ask the network admin to approve it; HTTPS retries automatically afterwards.";
        port_conflict => "Tailscale 的 HTTPS 端口已被其他 Serve 或 Funnel 配置占用。请在 Tailscale 中处理后重试；原配置已保留。", "The Tailscale HTTPS port is used by another Serve or Funnel configuration. Resolve it in Tailscale and retry; the previous configuration is kept.";
        tls_pending => "HTTPS 证书或连接尚未就绪，正在重试。请检查 Tailscale 的 HTTPS 授权与网络连接。", "The HTTPS certificate or connection is not ready yet; retrying. Check the Tailscale HTTPS authorization and the network.";
        identity_changed => "Tailscale 节点或域名已变化，请点击重试 HTTPS 连接确认新入口。", "The Tailscale node or domain changed. Retry the HTTPS connection to confirm the new entry.";
        state_unreadable => "无法读取有效的 Tailscale 状态或 HTTPS 配置。请打开 Tailscale 检查状态后重试。", "Cannot read a valid Tailscale state or HTTPS configuration. Check Tailscale, then retry.";
        https_failed => "暂时无法建立 Tailscale HTTPS。请确认 Tailscale 已登录、连接且允许命令行访问，再重试。", "Cannot establish Tailscale HTTPS right now. Confirm Tailscale is signed in, connected and allows CLI access, then retry.";
        /// `{}` is the connection mode label (`HTTPS`/`HTTP`).
        connecting => "正在连接 Tailscale {}…", "Connecting Tailscale {}…";
        certificate_preparing => "正在准备 HTTPS 证书与转发…", "Preparing the HTTPS certificate and forwarding…";
        authorization_required => "首次使用需要在 Tailscale 官方页面授权 HTTPS。完成后会自动继续连接。", "First use needs HTTPS authorization on the official Tailscale page. The connection continues automatically afterwards.";
        ready => "HTTPS 已连接，可复制地址在已连接 Tailscale 的设备上访问。", "HTTPS is connected. Copy the address to open it on devices joined to Tailscale.";
        migration_pending => "旧 Tailscale 入口尚未确认。请选择连接方式并开启，手机可能需要在新地址重新配对。", "The previous Tailscale entry is not confirmed. Choose a connection mode and enable it; phones may need to pair again on the new address.";
        updating_mode => "正在更新 Tailscale 连接方式…", "Updating the Tailscale connection mode…";
        http_disconnected => "Tailscale 已断开。请打开 Tailscale 并连接，连接后会自动重试 HTTP。", "Tailscale is disconnected. Open Tailscale and connect; HTTP retries automatically afterwards.";
        http_login_required => "Tailscale 尚未登录。请打开 Tailscale 完成登录，连接后会自动重试 HTTP。", "Tailscale is not signed in. Open Tailscale and sign in; HTTP retries automatically afterwards.";
        http_device_approval => "此设备尚未获准加入 Tailscale 网络，请联系网络管理员批准，随后会自动重试 HTTP。", "This device is not approved on the Tailscale network yet. Ask the network admin to approve it; HTTP retries automatically afterwards.";
        http_port_conflict => "Tailscale 的 HTTP 端口已被占用。请处理占用后重试；已保存的地址不会自动更换。", "The Tailscale HTTP port is already in use. Free it and retry; the saved address is not replaced automatically.";
        http_identity_changed => "Tailscale 节点或 IP 已变化，请点击重试 HTTP 连接确认新入口。", "The Tailscale node or IP changed. Retry the HTTP connection to confirm the new entry.";
        http_state_unreadable => "无法读取有效的 Tailscale 节点和 IP，请打开 Tailscale 检查状态后重试。", "Cannot read a valid Tailscale node and IP. Check Tailscale, then retry.";
        http_failed => "暂时无法建立 Tailscale HTTP。请确认 Tailscale 已登录、连接且允许命令行访问，再重试。", "Cannot establish Tailscale HTTP right now. Confirm Tailscale is signed in, connected and allows CLI access, then retry.";
        http_ready => "HTTP 已连接，可复制地址在已连接 Tailscale 的设备上访问。浏览器一键复制可能受限。", "HTTP is connected. Copy the address to open it on devices joined to Tailscale; one-click copy in the browser may be limited.";
    }
}

/// ADR0385 user-owned Cloudflare relay deployment and connection errors.
pub mod relay {
    use vibe_protocol::Locale;
    messages! {
        token_required => "请先填写 Cloudflare API Token。", "Enter a Cloudflare API token first.";
        token_invalid => "Cloudflare 拒绝了此 API Token，请确认令牌有效且包含 Workers 脚本编辑与账户读取权限。", "Cloudflare rejected this API token. Make sure it is valid and has Workers Scripts edit and Account read permissions.";
        no_account => "此 API Token 无法访问任何 Cloudflare 账户。", "This API token cannot access any Cloudflare account.";
        no_subdomain => "此 Cloudflare 账户尚未开通 workers.dev 子域。请先在 Cloudflare 控制台打开一次 Workers 页面完成开通，或改用自定义域名。", "This Cloudflare account has no workers.dev subdomain yet. Open the Workers page in the Cloudflare dashboard once to set it up, or use a custom domain.";
        domain_invalid => "自定义域名格式不正确，请填写如 relay.example.com 的完整域名。", "The custom domain is invalid. Enter a full name such as relay.example.com.";
        zone_not_found => "在此账户中找不到该自定义域名所属的站点（Zone）。请确认域名已托管在同一 Cloudflare 账户，且令牌包含 Zone 读取与 Workers 路由编辑权限。", "No zone for this custom domain was found in the account. Make sure the domain is on the same Cloudflare account and the token has Zone read and Workers Routes edit permissions.";
        rejected => "Cloudflare 未接受部署请求，请稍后重试或检查令牌权限。", "Cloudflare did not accept the deployment. Retry later or check the token permissions.";
        unreachable => "无法连接 Cloudflare API。可能是网络环境原因，部分地区需要电脑配置代理后重试。", "Cannot reach the Cloudflare API. The network environment may be the cause; some regions need a proxy configured on the computer.";
        not_deployed => "中继尚未部署，请先填写 API Token 完成部署。", "The relay is not deployed yet. Enter an API token to deploy it first.";
        credentials_unavailable => "无法读取本机保存的中继凭据，请重新部署中继。", "Cannot read the relay credentials stored on this computer. Deploy the relay again.";
    }
}

/// Platform helpers that surface their own user-visible text.
pub mod platform {
    use vibe_protocol::Locale;
    messages! {
        tailscale_connected => "已确认 Tailscale 网络连接，开启访问入口时将进一步检查。", "Tailscale network connection confirmed. Enabling the access entry checks it further.";
        tailscale_installed => "Tailscale 已安装，请打开应用检查连接。", "Tailscale is installed. Open the app to check the connection.";
        tailscale_missing => "请安装 Tailscale，并在两台设备上登录同一账号。", "Install Tailscale and sign in with the same account on both devices.";
        tailscale_running => "Tailscale 已连接，可开启访问入口。", "Tailscale is connected. You can enable the access entry.";
        tailscale_running_without_ipv4 => "Tailscale 已连接，但没有可用的 Tailscale IPv4 地址。", "Tailscale is connected but has no usable Tailscale IPv4 address.";
        tailscale_stopped => "Tailscale 已断开，请在 Tailscale 中打开连接。", "Tailscale is disconnected. Turn the connection on in Tailscale.";
        tailscale_needs_login => "Tailscale 尚未登录，请打开 Tailscale 完成登录。", "Tailscale is not signed in. Open Tailscale and sign in.";
        tailscale_needs_machine_auth => "此设备尚未获准加入 Tailscale 网络，请联系网络管理员批准。", "This device is not approved on the Tailscale network yet. Ask the network admin to approve it.";
        tailscale_starting => "Tailscale 正在连接，请稍候。", "Tailscale is connecting. Please wait.";
        tailscale_unknown => "无法确认 Tailscale 连接状态，请在应用中检查。", "Cannot confirm the Tailscale connection state. Check the app.";
        tailscale_state_unreadable => "无法读取 Tailscale 状态，请在其应用中检查。", "Cannot read the Tailscale state. Check its app.";
        choose_project_directory => "选择可新建 AI 会话的项目目录", "Choose the project directory for a new AI session";
        save_text_as => "另存为", "Save As";
        webhook_url_invalid => "通知通道地址无效，请重新填写官方 webhook 地址。", "The notification channel URL is invalid. Enter the official webhook URL again.";
        webhook_send_failed => "通知通道未确认发送成功，请检查网络和 webhook 配置。", "The notification channel did not confirm delivery. Check the network and the webhook configuration.";
        guard_default_continuation => "继续", "Continue";
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(locale: Locale) -> Vec<&'static str> {
        let mut values = Vec::new();
        values.extend(notification_and_attention(locale));
        values.extend(delivery_and_desktop(locale));
        values.extend(interaction_and_access(locale));
        values.extend(platform_text(locale));
        values.extend([
            relay::token_required(locale),
            relay::token_invalid(locale),
            relay::no_account(locale),
            relay::no_subdomain(locale),
            relay::domain_invalid(locale),
            relay::zone_not_found(locale),
            relay::rejected(locale),
            relay::unreachable(locale),
            relay::not_deployed(locale),
            relay::credentials_unavailable(locale),
        ]);
        values
    }

    fn notification_and_attention(locale: Locale) -> Vec<&'static str> {
        vec![
            notification::summary_title(locale),
            notification::summary_body(locale),
            notification::reply_completed(locale),
            notification::reply_failed(locale),
            notification::guard_paused(locale),
            notification::unknown_session_name(locale),
            notification::unknown_project_path(locale),
            notification::no_reply_snippet(locale),
            notification::failed_without_reply(locale),
            notification::test_title(locale),
            notification::test_snippet(locale),
            notification::test_project(locale),
            attention::channel_system(locale),
            attention::channel_dingtalk(locale),
            attention::channel_wecom(locale),
            attention::channel_web_push(locale),
            attention::web_push_no_subscription(locale),
            attention::read_failed(locale),
            attention::update_failed(locale),
            attention::queue_clear_failed(locale),
            attention::settings_open_failed(locale),
        ]
    }

    fn delivery_and_desktop(locale: Locale) -> Vec<&'static str> {
        vec![
            delivery::permission_unknown(locale),
            delivery::delivery_unconfirmed(locale),
            delivery::channel_unconfirmed(locale),
            delivery::initialize_failed(locale),
            delivery::enable_system_first(locale),
            delivery::unknown_channel(locale),
            delivery::channel_not_configured(locale),
            desktop::mini_session_unavailable(locale),
            desktop::mini_open_failed(locale),
            desktop::window_unsupported(locale),
            desktop::mini_window_title(locale),
            desktop::mini_create_failed(locale),
            desktop::mini_show_failed(locale),
            desktop::pin_failed(locale),
            desktop::pin_read_failed(locale),
            desktop::pin_confirm_failed(locale),
            desktop::window_state_read_failed(locale),
            desktop::mini_summary_read_failed(locale),
            desktop::session_open_failed(locale),
            desktop::main_window_config_unavailable(locale),
            desktop::main_window_create_failed(locale),
            desktop::main_window_show_failed(locale),
            desktop::navigation_read_failed(locale),
            desktop::navigation_confirm_failed(locale),
            desktop::main_window_only(locale),
            desktop::project_conflict(locale),
            desktop::project_invalid(locale),
            desktop::project_missing(locale),
            desktop::operation_unconfirmed(locale),
            desktop::service_unreachable(locale),
            desktop::directory_pick_failed(locale),
            desktop::config_conflict(locale),
            desktop::config_missing(locale),
            desktop::config_file_unreadable(locale),
            desktop::config_codex_invalid(locale),
            desktop::config_claude_invalid(locale),
            desktop::config_custom_auth(locale),
            desktop::config_invalid_or_full(locale),
            desktop::config_unconfirmed(locale),
            desktop::config_service_unreachable(locale),
            desktop::config_diagnostic_no_endpoint(locale),
            desktop::config_diagnostic_busy(locale),
            desktop::automation_conflict(locale),
            desktop::automation_target_unknown(locale),
            desktop::automation_outcome_unknown(locale),
            desktop::automation_unsupported(locale),
            desktop::automation_unfinished(locale),
            desktop::automation_service_unreachable(locale),
            desktop::invalid_task_id(locale),
            desktop::claude_settings_changed(locale),
            desktop::claude_directory_invalid(locale),
            desktop::claude_manage_failed(locale),
            desktop::pi_manage_failed(locale),
            desktop::agy_manage_failed(locale),
            desktop::service_incompatible(locale),
            desktop::tailscale_open_failed(locale),
            desktop::authorization_expired(locale),
            desktop::authorization_open_failed(locale),
            desktop::remote_disabled(locale),
            desktop::no_access_address(locale),
            desktop::browser_open_failed(locale),
            desktop::service_ok_detail(locale),
            desktop::unknown_time(locale),
            desktop::terminal_input_empty(locale),
            desktop::terminal_input_invalid(locale),
            desktop::control_key_invalid(locale),
            desktop::terminal_input_kind_invalid(locale),
            desktop::conversation_message_invalid(locale),
            desktop::native_turn_invalid(locale),
            desktop::guard_identity_required(locale),
            desktop::guard_retry_invalid(locale),
            desktop::notifications_unconfirmed(locale),
            desktop::channels_unconfirmed(locale),
            desktop::settings_update_failed(locale),
            desktop::http_fallback_unsupported(locale),
            desktop::pairing_identity_invalid(locale),
            desktop::device_identity_invalid(locale),
            desktop::terminal_identity_invalid(locale),
            desktop::host_generation_invalid(locale),
            desktop::session_identity_invalid(locale),
            desktop::tool_kind_invalid(locale),
            desktop::service_rejected(locale),
            desktop::service_unreachable_no_retry(locale),
            desktop::capability_planned(locale),
            desktop::service_disconnected(locale),
        ]
    }

    fn interaction_and_access(locale: Locale) -> Vec<&'static str> {
        vec![
            interaction::question_title(locale),
            interaction::command_approval(locale),
            interaction::file_change_approval(locale),
            interaction::network_approval(locale),
            interaction::permission_approval(locale),
            interaction::tool_approval(locale),
            interaction::permission_turn(locale),
            interaction::permission_turn_detail(locale),
            interaction::permission_session(locale),
            interaction::permission_session_detail(locale),
            interaction::permission_deny(locale),
            interaction::allow_once(locale),
            interaction::deny(locale),
            interaction::cancel_action(locale),
            interaction::rule_session(locale),
            interaction::rule_session_detail(locale),
            interaction::rule_local(locale),
            interaction::rule_local_detail(locale),
            interaction::rule_project(locale),
            interaction::rule_project_detail(locale),
            interaction::rule_user(locale),
            interaction::rule_user_detail(locale),
            interaction::whole_tool(locale),
            interaction::scope_rules(locale),
            interaction::allow_command_rule(locale),
            interaction::command_prefix(locale),
            interaction::allow_network_rule(locale),
            interaction::deny_network_rule(locale),
            interaction::host_persist(locale),
            access::disabled(locale),
            access::check_stopped(locale),
            access::unconfirmed(locale),
            access::disconnected(locale),
            access::login_required(locale),
            access::device_approval(locale),
            access::port_conflict(locale),
            access::tls_pending(locale),
            access::identity_changed(locale),
            access::state_unreadable(locale),
            access::https_failed(locale),
            access::connecting(locale),
            access::certificate_preparing(locale),
            access::authorization_required(locale),
            access::ready(locale),
            access::migration_pending(locale),
            access::updating_mode(locale),
            access::http_disconnected(locale),
            access::http_login_required(locale),
            access::http_device_approval(locale),
            access::http_port_conflict(locale),
            access::http_identity_changed(locale),
            access::http_state_unreadable(locale),
            access::http_failed(locale),
            access::http_ready(locale),
        ]
    }

    fn platform_text(locale: Locale) -> Vec<&'static str> {
        vec![
            platform::tailscale_connected(locale),
            platform::tailscale_installed(locale),
            platform::tailscale_missing(locale),
            platform::tailscale_running(locale),
            platform::tailscale_running_without_ipv4(locale),
            platform::tailscale_stopped(locale),
            platform::tailscale_needs_login(locale),
            platform::tailscale_needs_machine_auth(locale),
            platform::tailscale_starting(locale),
            platform::tailscale_unknown(locale),
            platform::tailscale_state_unreadable(locale),
            platform::choose_project_directory(locale),
            platform::save_text_as(locale),
            platform::webhook_url_invalid(locale),
            platform::webhook_send_failed(locale),
            platform::guard_default_continuation(locale),
        ]
    }

    fn placeholders(value: &str) -> usize {
        value.matches("{}").count()
    }

    #[test]
    fn english_entries_never_contain_chinese_text() {
        let chinese = |value: &str| {
            value.chars().any(|character| {
                matches!(character as u32, 0x3000..=0x303f | 0x3400..=0x9fff | 0xff00..=0xffef)
            })
        };
        for value in all(Locale::EnUs) {
            assert!(!chinese(value), "untranslated English entry: {value}");
        }
    }

    #[test]
    fn both_locales_keep_the_same_placeholder_count() {
        let zh = all(Locale::ZhCn);
        let en = all(Locale::EnUs);
        assert_eq!(zh.len(), en.len());
        for index in 0..zh.len() {
            assert_eq!(
                placeholders(zh[index]),
                placeholders(en[index]),
                "placeholder mismatch: {} / {}",
                zh[index],
                en[index]
            );
        }
    }

    #[test]
    fn chinese_entries_stay_in_chinese() {
        for value in all(Locale::ZhCn) {
            assert!(
                value.chars().any(|c| matches!(c as u32, 0x3400..=0x9fff)),
                "missing Chinese source text: {value}"
            );
        }
    }
}
