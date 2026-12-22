//! The fixed texts of chat answers. Command names and what the backend, an exchange or a model
//! says stay as they are.

use super::parse::Kind;
use crate::runtime::notify_message::Language;

/// One text a row, in the order of [`words`]: a language left out does not compile.
macro_rules! words {
    ($($name:ident: $en:literal, $zh_hant:literal, $zh_hans:literal, $ja:literal;)*) => {
        pub(super) struct Words {
            $(pub(super) $name: &'static str,)*
        }
        static EN: Words = Words { $($name: $en,)* };
        static ZH_HANT: Words = Words { $($name: $zh_hant,)* };
        static ZH_HANS: Words = Words { $($name: $zh_hans,)* };
        static JA: Words = Words { $($name: $ja,)* };
    };
}

words! {
    command_list:
        "Commands",
        "指令",
        "指令",
        "コマンド";
    unknown:
        "There is no such command",
        "沒有這個指令",
        "没有这个指令",
        "そのコマンドはありません";
    usage:
        "Type it like this",
        "請這樣輸入",
        "请这样输入",
        "このように入力してください";
    no_permission:
        "This plugin may not do that",
        "這個外掛沒有這項權限",
        "这个插件没有这项权限",
        "このプラグインにはその権限がありません";
    too_old:
        "That was sent too long ago, so nothing was done. Send it again.",
        "這則訊息送出太久了，沒有執行。請重新傳送。",
        "这条消息发送太久了，没有执行。请重新发送。",
        "送信から時間が経ちすぎているため実行していません。もう一度送信してください。";
    slow_down:
        "Too many commands in a minute. Wait a moment.",
        "一分鐘內的指令太多了，請稍候。",
        "一分钟内的指令太多了，请稍候。",
        "1 分間のコマンドが多すぎます。少しお待ちください。";
    busy:
        "Too many commands are still running. Try again in a moment.",
        "還有太多指令在執行，請稍後再試。",
        "还有太多指令在执行，请稍后再试。",
        "実行中のコマンドが多すぎます。少し待ってからもう一度お試しください。";
    failed:
        "That did not work",
        "沒有成功",
        "没有成功",
        "実行できませんでした";
    not_found_account:
        "No account is called “{}”",
        "找不到叫「{}」的帳戶",
        "找不到叫“{}”的账户",
        "「{}」という口座はありません";
    not_found_agent:
        "No agent is called “{}”",
        "找不到叫「{}」的代理",
        "找不到叫“{}”的代理",
        "「{}」というエージェントはありません";
    not_found_signal:
        "No suggestion “{}” is waiting",
        "沒有等待中的建議「{}」",
        "没有等待中的建议“{}”",
        "待機中の提案「{}」はありません";
    choose:
        "More than one fits. Use the id after the colon:",
        "符合的不只一個，請改用冒號後面的代號：",
        "符合的不止一个，请改用冒号后面的代号：",
        "複数該当します。コロンの後の ID を使ってください：";
    more:
        "…and {} more",
        "…還有 {} 項",
        "…还有 {} 项",
        "…ほか {} 件";
    status:
        "Status",
        "狀態",
        "状态",
        "状態";
    positions:
        "Positions",
        "持倉",
        "持仓",
        "ポジション";
    agents:
        "Agents",
        "代理",
        "代理",
        "エージェント";
    signals:
        "Suggestions",
        "建議",
        "建议",
        "提案";
    no_accounts:
        "There are no accounts yet",
        "還沒有帳戶",
        "还没有账户",
        "口座はまだありません";
    no_positions:
        "No open positions",
        "沒有持倉",
        "没有持仓",
        "ポジションはありません";
    which_agent:
        "Which agent?",
        "哪個 Agent？",
        "哪个 Agent？",
        "どのエージェント？";
    which_signal:
        "Which suggestion?",
        "哪個建議？",
        "哪个建议？",
        "どの提案？";
    which_pair:
        "Which pair?",
        "哪個交易對？",
        "哪个交易对？",
        "どの銘柄？";
    which_mode:
        "Which mode?",
        "哪種模式？",
        "哪种模式？",
        "どのモード？";
    recent_trades:
        "Recent trades",
        "最近成交",
        "最近成交",
        "最近の約定";
    no_trades:
        "No trades yet",
        "還沒有成交",
        "还没有成交",
        "約定はまだありません";
    buy:
        "BUY",
        "買入",
        "买入",
        "買い";
    sell:
        "SELL",
        "賣出",
        "卖出",
        "売り";
    quantity:
        "Quantity",
        "數量",
        "数量",
        "数量";
    price:
        "Price",
        "價格",
        "价格",
        "価格";
    fee:
        "Fee",
        "手續費",
        "手续费",
        "手数料";
    no_agents:
        "There are no agents yet",
        "還沒有代理",
        "还没有代理",
        "エージェントはまだありません";
    no_signals:
        "No suggestions are waiting",
        "沒有等待中的建議",
        "没有等待中的建议",
        "待機中の提案はありません";
    paper:
        "Paper",
        "模擬",
        "模拟",
        "ペーパー";
    replay:
        "Replay",
        "重播",
        "回放",
        "リプレイ";
    demo:
        "Demo",
        "模擬盤",
        "模拟盘",
        "デモ";
    live:
        "Live",
        "實盤",
        "实盘",
        "実取引";
    equity:
        "Equity",
        "權益",
        "权益",
        "純資産";
    today:
        "Today (UTC)",
        "今日（UTC）",
        "今日（UTC）",
        "本日（UTC）";
    open_pnl:
        "Open PnL",
        "未實現損益",
        "未实现盈亏",
        "含み損益";
    armed:
        "Armed",
        "下單已啟用",
        "下单已启用",
        "発注有効";
    not_armed:
        "Not armed",
        "下單未啟用",
        "下单未启用",
        "発注無効";
    not_connected:
        "Not connected",
        "未連線",
        "未连接",
        "未接続";
    size:
        "Size",
        "數量",
        "数量",
        "数量";
    entry:
        "Entry",
        "開倉價",
        "开仓价",
        "建値";
    mark:
        "Mark",
        "標記價格",
        "标记价格",
        "マーク価格";
    stop:
        "Stop",
        "停損",
        "止损",
        "損切り";
    target:
        "Target",
        "停利",
        "止盈",
        "利確";
    account:
        "Account",
        "帳戶",
        "账户",
        "口座";
    agent:
        "Agent",
        "代理",
        "代理",
        "エージェント";
    pair:
        "Pair",
        "交易對",
        "交易对",
        "銘柄";
    action:
        "Action",
        "動作",
        "动作",
        "アクション";
    mode:
        "Mode",
        "模式",
        "模式",
        "モード";
    expires:
        "Expires",
        "到期",
        "到期",
        "期限";
    result:
        "Result",
        "損益",
        "盈亏",
        "損益";
    win_rate:
        "Win rate",
        "勝率",
        "胜率",
        "勝率";
    trades:
        "Trades",
        "交易次數",
        "交易次数",
        "取引数";
    no_result:
        "Cannot be told apart from another agent on the same pair",
        "同一交易對有其他代理，無法分開計算",
        "同一交易对有其他代理，无法分开计算",
        "同じ銘柄を別のエージェントも取引しているため、分けて計算できません";
    last_decisions:
        "Last decisions",
        "最近的決策",
        "最近的决策",
        "最近の判断";
    paused:
        "{} paused",
        "{} 已暫停",
        "{} 已暂停",
        "{} を一時停止しました";
    stopped_all:
        "Everything is stopped",
        "已全部停止",
        "已全部停止",
        "すべて停止しました";
    stopped_agents:
        "Agents stopped",
        "已停止的代理",
        "已停止的代理",
        "停止したエージェント";
    disarmed:
        "{} is disarmed",
        "{} 已停用下單",
        "{} 已停用下单",
        "{} の発注を無効にしました";
    dismissed:
        "Suggestion dismissed",
        "已略過建議",
        "已忽略建议",
        "提案を見送りました";
    signal_mode:
        "{} now only suggests (SIGNAL)",
        "{} 現在只提供建議（SIGNAL）",
        "{} 现在只提供建议（SIGNAL）",
        "{} は提案のみになりました（SIGNAL）";
    auto_mode:
        "{} now trades by itself (AUTO)",
        "{} 現在會自動下單（AUTO）",
        "{} 现在会自动下单（AUTO）",
        "{} は自動で発注します（AUTO）";
    started:
        "{} started",
        "{} 已啟動",
        "{} 已启动",
        "{} を開始しました";
    resumed:
        "{} resumed",
        "{} 已恢復",
        "{} 已恢复",
        "{} を再開しました";
    closed:
        "Position closed",
        "已平倉",
        "已平仓",
        "ポジションを決済しました";
    close_sent:
        "Close order sent, not filled yet",
        "平倉單已送出，尚未成交",
        "平仓单已发送，尚未成交",
        "決済注文を送信しました（未約定）";
    close_rejected:
        "The close order was rejected",
        "平倉單被拒絕",
        "平仓单被拒绝",
        "決済注文が拒否されました";
    executed:
        "Suggestion handled",
        "建議已處理",
        "建议已处理",
        "提案を処理しました";
    fill_price:
        "Fill price",
        "成交價",
        "成交价",
        "約定価格";
    outcome:
        "Outcome",
        "結果",
        "结果",
        "結果";
    confirm:
        "Confirm",
        "確認",
        "确认",
        "確認";
    cancel:
        "Cancel",
        "取消",
        "取消",
        "キャンセル";
    confirm_note:
        "Nothing happens until you confirm, within 60 seconds.",
        "在 60 秒內按下確認才會執行。",
        "在 60 秒内按下确认才会执行。",
        "60 秒以内に確認するまで何も実行されません。";
    start_q:
        "Start {}?",
        "要啟動 {} 嗎？",
        "要启动 {} 吗？",
        "{} を開始しますか？";
    resume_q:
        "Resume {}?",
        "要恢復 {} 嗎？",
        "要恢复 {} 吗？",
        "{} を再開しますか？";
    close_q:
        "Close this position?",
        "要平掉這個倉位嗎？",
        "要平掉这个仓位吗？",
        "このポジションを決済しますか？";
    execute_q:
        "Execute this suggestion?",
        "要執行這個建議嗎？",
        "要执行这个建议吗？",
        "この提案を実行しますか？";
    auto_q:
        "Let {} trade by itself?",
        "要讓 {} 自動下單嗎？",
        "要让 {} 自动下单吗？",
        "{} に自動で発注させますか？";
    tell_q:
        "Send this to {}? It may trade at once.",
        "要把這則訊息傳給 {} 嗎？它可能會立刻下單。",
        "要把这条消息发给 {} 吗？它可能会立刻下单。",
        "{} に送りますか？すぐに発注することがあります。";
    cancelled:
        "Cancelled. Nothing was done.",
        "已取消，沒有執行。",
        "已取消，没有执行。",
        "キャンセルしました。何も実行していません。";
    gone:
        "This button was used, has expired or is not yours. Send the command again.",
        "這個按鈕已用過、已過期，或不是給你的。請重新傳送指令。",
        "这个按钮已用过、已过期，或不是给你的。请重新发送指令。",
        "このボタンは使用済みか期限切れ、またはあなた宛てではありません。コマンドを送り直してください。";
    changed:
        "This changed since you were asked, so nothing was done. Send the command again.",
        "內容在詢問後已改變，所以沒有執行。請重新傳送指令。",
        "内容在询问后已改变，所以没有执行。请重新发送指令。",
        "確認の後に内容が変わったため、何も実行していません。コマンドを送り直してください。";
    no_position:
        "There is no such position",
        "沒有這個倉位",
        "没有这个仓位",
        "そのポジションはありません";
    which_side:
        "There is a long and a short. Add long or short at the end.",
        "同時有多單和空單，請在最後加上 long 或 short。",
        "同时有多单和空单，请在最后加上 long 或 short。",
        "買いと売りの両方があります。最後に long か short を付けてください。";
    answered:
        "{} answered",
        "{} 的回覆",
        "{} 的回复",
        "{} の回答";
    not_read:
        "{} did not read your message",
        "{} 沒有讀到你的訊息",
        "{} 没有读到你的消息",
        "{} はメッセージを読みませんでした";
    still_running:
        "{} is still working. Its answer will be in MochiPrep.",
        "{} 還在處理，結果會顯示在 MochiPrep。",
        "{} 还在处理，结果会显示在 MochiPrep。",
        "{} はまだ処理中です。結果は MochiPrep に表示されます。";
    last:
        "Last price",
        "最新價",
        "最新价",
        "現在値";
    chart_note:
        "Times are UTC.",
        "時間為 UTC。",
        "时间为 UTC。",
        "時刻は UTC です。";
    no_candles:
        "There are no candles for this pair",
        "這個交易對沒有 K 線",
        "这个交易对没有 K 线",
        "この銘柄のローソク足はありません";
    no_pair:
        "No account's exchange lists “{}”",
        "沒有帳戶的交易所有「{}」",
        "没有账户的交易所有“{}”",
        "口座の取引所に「{}」はありません";
    which_exchange:
        "More than one exchange lists it. Add an account at the end.",
        "不只一家交易所有這個交易對，請在最後加上帳戶。",
        "不止一家交易所有这个交易对，请在最后加上账户。",
        "複数の取引所にあります。最後に口座を付けてください。";
}

impl Words {
    pub(super) fn not_found(&self, kind: Kind) -> &'static str {
        match kind {
            Kind::Account => self.not_found_account,
            Kind::Agent => self.not_found_agent,
            Kind::Signal => self.not_found_signal,
        }
    }
}

pub(super) fn words(language: Language) -> &'static Words {
    match language {
        Language::En => &EN,
        Language::ZhHant => &ZH_HANT,
        Language::ZhHans => &ZH_HANS,
        Language::Ja => &JA,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing text does not compile; a place for a name that a translation lost would.
    #[test]
    fn every_language_keeps_the_place_for_a_name() {
        for words in [&EN, &ZH_HANT, &ZH_HANS, &JA] {
            for text in [
                words.not_found_account,
                words.not_found_agent,
                words.not_found_signal,
                words.more,
                words.paused,
                words.disarmed,
                words.signal_mode,
                words.auto_mode,
                words.started,
                words.resumed,
                words.start_q,
                words.resume_q,
                words.auto_q,
                words.tell_q,
                words.answered,
                words.not_read,
                words.still_running,
                words.no_pair,
            ] {
                assert_eq!(text.matches("{}").count(), 1, "{text}");
            }
        }
    }
}
