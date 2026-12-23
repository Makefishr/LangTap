use windows::core::GUID;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    MicrosoftPinyin,
    Sogou,
    WeType,
    Weasel,
    Generic,
}

impl Provider {
    pub(crate) fn specialized(self) -> bool {
        matches!(self, Self::Sogou | Self::WeType | Self::Weasel)
    }

    pub(crate) fn label(self) -> Option<&'static str> {
        match self {
            Self::MicrosoftPinyin => Some("微软拼音"),
            Self::Sogou => Some("搜狗拼音"),
            Self::WeType => Some("微信输入法"),
            Self::Weasel => Some("小狼毫"),
            Self::Generic => None,
        }
    }
}

pub(super) fn classify(service: GUID, description: &str) -> Provider {
    // Service identities, not keyboard-layout handles. Several Chinese TIPs
    // can share the exact same HKL, even while running side by side.
    match service.to_u128() {
        0x81d4e9c9_1d3b_41bc_9e6c_4b40bf79e35e => Provider::MicrosoftPinyin,
        0xe7ea138e_69f8_11d7_a6ea_00065b844310 => Provider::Sogou,
        0x86598fb9_66a2_463e_b9c2_aeb906d477ad => Provider::WeType,
        0xa3f4cded_b1e9_41ee_9ca6_7b4d0de6cb0a => Provider::Weasel,
        _ => {
            let name = description.trim().to_ascii_lowercase();
            let stem = name
                .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
                .trim_end();
            match stem {
                "微软拼音" | "microsoft pinyin" => Provider::MicrosoftPinyin,
                "搜狗拼音"
                | "搜狗拼音输入法"
                | "搜狗输入法"
                | "sogou pinyin"
                | "sogou input method" => Provider::Sogou,
                "微信输入法" | "微信键盘" | "wetype" | "wechat input" | "weixin input" => {
                    Provider::WeType
                }
                "小狼毫" | "小狼毫输入法" | "小狼毫輸入法" | "weasel" | "rime weasel" => {
                    Provider::Weasel
                }
                _ => Provider::Generic,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_localized_names_are_fallbacks_only() {
        for (name, expected) in [
            ("搜狗拼音输入法 16.0", Provider::Sogou),
            ("Sogou Pinyin", Provider::Sogou),
            ("微信输入法", Provider::WeType),
            ("WeType", Provider::WeType),
            ("WeChat Input", Provider::WeType),
            ("小狼毫", Provider::Weasel),
            ("Rime Weasel", Provider::Weasel),
            ("My WeType Helper", Provider::Generic),
            ("微信", Provider::Generic),
            ("搜狗五笔输入法", Provider::Generic),
        ] {
            assert_eq!(classify(GUID::zeroed(), name), expected, "{name}");
        }
        let ms = GUID::from_u128(0x81d4e9c9_1d3b_41bc_9e6c_4b40bf79e35e);
        assert_eq!(classify(ms, "微信输入法"), Provider::MicrosoftPinyin);
    }

    #[test]
    fn same_chinese_layout_can_host_distinct_text_services() {
        for (id, expected) in [
            (
                0x81d4e9c9_1d3b_41bc_9e6c_4b40bf79e35e,
                Provider::MicrosoftPinyin,
            ),
            (0xe7ea138e_69f8_11d7_a6ea_00065b844310, Provider::Sogou),
            (0x86598fb9_66a2_463e_b9c2_aeb906d477ad, Provider::WeType),
            (0xa3f4cded_b1e9_41ee_9ca6_7b4d0de6cb0a, Provider::Weasel),
        ] {
            assert_eq!(classify(GUID::from_u128(id), ""), expected);
        }
    }
}
