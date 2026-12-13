//! OCR 文本规范化。
//!
//! 游戏同时有简繁两套字形（国际服英文、国服中文为主、港台繁体也出现过），
//! 识别结果的差异必须在这里抹平——**在进任何判定之前**。
//! 顺序不能换：全角转半角 → 去标点空白 → 繁简替换 → 小写。
//! 换顺序会让「：」这类全角标点留在字符串里，导致 `contains("比赛")` 匹配不上。

/// 繁 → 简 替换表（只覆盖游戏里真实出现过的字，不做全量转换）。
///
/// 每一条都来自实际误判：漏一条就会出现「繁体界面认不出」。
pub const REPLACEMENTS: &[(&str, &str)] = &[
    ("聯", "联"),
    ("賽", "赛"),
    ("賽事", "赛事"),
    ("難", "难"),
    ("選擇", "选择"),
    ("等級", "等级"),
    ("獎", "奖"),
    ("勵", "励"),
    ("獲", "获"),
    ("勝", "胜"),
    ("敗", "败"),
    ("場", "场"),
    ("開始", "开始"),
    ("結", "结"),
    ("束", "束"),
    ("繼", "继"),
    ("續", "续"),
    ("確", "确"),
    ("認", "认"),
    ("設", "设"),
    ("置", "置"),
    ("隊", "队"),
    ("員", "员"),
    ("換", "换"),
    ("訓", "训"),
    ("練", "练"),
    ("購", "购"),
    ("買", "买"),
    ("簽", "签"),
    ("約", "约"),
    ("獎勵", "奖励"),
    ("級", "级"),
    ("別", "别"),
    ("數", "数"),
    ("據", "据"),
    ("顯", "显"),
    ("示", "示"),
    // 难度档位（七档全部要有繁体映射，否则港台服/国服识别不到）
    ("傳", "传"),
    ("奇", "奇"),
    ("業", "业"),
    ("餘", "余"),
    ("標", "标"),
    ("準", "准"),
    ("職", "职"),
    ("頂", "顶"),
    ("尖", "尖"),
    ("員", "员"),
    ("超", "超"),
    ("級", "级"),
    ("球", "球"),
    ("星", "星"),
    ("新", "新"),
    ("手", "手"),
    ("戰", "战"),
    ("單", "单"),
    ("組", "组"),
    ("積", "积"),
    ("詳", "详"),
    ("進", "进"),
    ("專", "专"),
    ("計", "计"),
    ("劃", "划"),
    ("對", "对"),
    ("陣", "阵"),
    ("彈", "弹"),
    ("離", "离"),
    ("選", "选"),
    ("擇", "择"),
    ("參", "参"),
    ("連", "连"),
    ("動", "动"),
    ("關", "关"),
    ("鍵", "键"),
    ("經", "经"),
    ("驗", "验"),
    ("狀", "状"),
    ("態", "态"),
    ("傑", "杰"),
    ("執", "执"),
    ("課", "课"),
    ("篩", "筛"),
    ("義", "义"),
    ("價", "价"),
    ("將", "将"),
    ("於", "于"),
    ("條", "条"),
    ("視", "视"),
    ("圖", "图"),
    ("樂", "乐"),
    ("備", "备"),
    ("畫", "画"),
    ("與", "与"),
    ("識", "识"),
    ("後", "后"),
    ("擬", "拟"),
    ("節", "节"),
    ("實", "实"),
    ("頁", "页"),
    ("時", "时"),
    ("國", "国"),
    ("際", "际"),
    ("總", "总"),
    ("輪", "轮"),
    ("佈", "布"),
    ("紀", "纪"),
    ("錄", "录"),
    ("間", "间"),
    ("昇", "升"),
    ("當", "当"),
    ("類", "类"),
    ("習", "习"),
    ("這", "这"),
    ("個", "个"),
    ("們", "们"),
    ("會", "会"),
    ("為", "为"),
    ("來", "来"),
    ("過", "过"),
    ("還", "还"),
    ("開", "开"),
    ("沒", "没"),
    ("從", "从"),
    ("點", "点"),
    ("擊", "击"),
    ("錯", "错"),
    ("誤", "误"),
    ("資", "资"),
    ("訊", "讯"),
    ("網", "网"),
    ("線", "线"),
    ("終", "终"),
    ("評", "评"),
    ("輸", "输"),
    ("贏", "赢"),
    ("統", "统"),
];

/// 归一化后的 OCR 文本。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OcrText {
    raw: String,
    norm: String,
}

impl OcrText {
    pub fn new(raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let norm = normalize(&raw);
        Self { raw, norm }
    }

    /// 原始识别结果（排障用）。
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// 归一化结果（**所有判定都应该用它**）。
    pub fn norm(&self) -> &str {
        &self.norm
    }

    pub fn is_empty(&self) -> bool {
        self.norm.is_empty()
    }

    /// 归一化后包含某个词。
    pub fn contains(&self, needle: &str) -> bool {
        self.norm.contains(&normalize(needle))
    }

    /// 归一化后等于某个词。
    pub fn eq(&self, other: &str) -> bool {
        self.norm == normalize(other)
    }

    /// 从归一化文本里取第一个整数（场次 / 组别 / 等级）。
    ///
    /// 游戏里数字常与文字混排（「場次 3/10」「等級：2x」），所以用扫描而非 split。
    pub fn first_int(&self) -> Option<i64> {
        let bytes: Vec<char> = self.norm.chars().collect();
        let mut start = None;
        let mut end = 0usize;
        for (i, c) in bytes.iter().enumerate() {
            if c.is_ascii_digit() || (*c == '-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
            {
                if start.is_none() {
                    start = Some(i);
                }
                end = i + 1;
            } else if start.is_some() {
                break;
            }
        }
        let s = start?;
        bytes[s..end].iter().collect::<String>().parse().ok()
    }

    /// 「x/y」形式的分数（场次进度、满级进度）。
    pub fn fraction(&self) -> Option<(i64, i64)> {
        let norm = &self.norm;
        let slash = norm.find('/')?;
        let left = &norm[..slash];
        let right = &norm[slash + 1..];

        let l = left
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let r = right
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>();
        if l.is_empty() || r.is_empty() {
            return None;
        }
        Some((l.parse().ok()?, r.parse().ok()?))
    }
}

/// 归一化主函数。
pub fn normalize(input: &str) -> String {
    // 1) 全角 → 半角（数字、字母、常见标点）
    let half = to_halfwidth(input);
    // 2) 去掉标点与空白，但保留两个功能性符号：
    //    `/` —— 场次进度「x/y」；`-` —— 负数差值（经验值/积分可能为负）。
    //    滤掉它们会让 fraction() 与 first_int() 在真实数据上失效。
    let stripped: String = half
        .chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c) || *c == '/' || *c == '-')
        .collect();
    // 3) 繁简替换
    let mut out = stripped;
    for (from, to) in REPLACEMENTS {
        if out.contains(from) {
            out = out.replace(from, to);
        }
    }
    // 4) 英文小写（中文不受影响）
    crate::lexicon::apply_overrides_owned(out.to_lowercase())
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn to_halfwidth(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            let u = c as u32;
            // 全角 ASCII（！～）→ 半角
            if (0xFF01..=0xFF5E).contains(&u) {
                char::from_u32(u - 0xFEE0).unwrap_or(c)
            } else if u == 0x3000 {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_and_spaces_removed() {
        let t = OcrText::new("我的联赛： 第 3 场 比赛");
        assert_eq!(t.norm(), "我的联赛第3场比赛");
    }

    #[test]
    fn slash_kept_for_fraction() {
        // 斜杠是分数分隔符，不能被当标点滤掉
        let t = OcrText::new("场次：3 / 10");
        assert_eq!(t.norm(), "场次3/10");
    }

    #[test]
    fn fullwidth_converted() {
        // 全角数字与字母都要转成半角，否则 first_int 取不到
        let t = OcrText::new("等級：２ｘ");
        assert_eq!(t.norm(), "等级2x");
    }

    #[test]
    fn traditional_converted() {
        let t = OcrText::new("聯賽等級");
        assert_eq!(t.norm(), "联赛等级");
        assert!(t.contains("联赛"));
    }

    #[test]
    fn contains_is_normalized() {
        let t = OcrText::new("選擇 賽事 難度");
        // 查询词本身带标点/繁体也要能匹配
        assert!(t.contains("选择赛事难度"));
        assert!(t.contains("選擇"));
    }

    #[test]
    fn first_int_basic() {
        assert_eq!(OcrText::new("场次 3/10").first_int(), Some(3));
        assert_eq!(OcrText::new("等级：2x").first_int(), Some(2));
        assert_eq!(OcrText::new("没有数字").first_int(), None);
    }

    #[test]
    fn first_int_negative() {
        assert_eq!(OcrText::new("差值 -5 点").first_int(), Some(-5));
    }

    #[test]
    fn fraction_parsed() {
        assert_eq!(OcrText::new("场次 3/10").fraction(), Some((3, 10)));
        assert_eq!(OcrText::new("经验 12/ 30 点").fraction(), Some((12, 30)));
        assert_eq!(OcrText::new("没有斜杠").fraction(), None);
    }

    #[test]
    fn empty_after_strip() {
        let t = OcrText::new("！@#￥%……&*（）");
        assert!(t.is_empty());
    }

    #[test]
    fn english_lowercased() {
        let t = OcrText::new("KEY MATCH");
        assert_eq!(t.norm(), "keymatch");
        assert!(t.contains("key match"));
    }

    #[test]
    fn chinese_preserved() {
        let t = OcrText::new("关键比赛");
        assert_eq!(t.norm(), "关键比赛");
    }
}
