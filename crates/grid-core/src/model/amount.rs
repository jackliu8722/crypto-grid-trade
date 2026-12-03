//! 精确十进制金额类型。
//!
//! 所有资产数值以 `rust_decimal::Decimal` 保存，序列化为字符串；
//! 构造与运算返回结构化错误，生产路径不 panic。

use rust_decimal::Decimal;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// 金额与步长运算的结构化错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmountError {
    /// 字符串无法解析为有限十进制。
    InvalidDecimal(String),
    /// 价格必须为正。
    NonPositivePrice,
    /// 数量或金额不允许为负。
    NegativeQuantity,
    /// 留币比例超出 `[0, 1]`。
    RatioOutOfRange,
    /// 除数或步长非正。
    InvalidDivisor,
    /// checked 运算溢出。
    Overflow,
}

impl fmt::Display for AmountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDecimal(s) => write!(f, "invalid decimal: {s}"),
            Self::NonPositivePrice => write!(f, "price must be positive"),
            Self::NegativeQuantity => write!(f, "quantity must not be negative"),
            Self::RatioOutOfRange => write!(f, "retention ratio must be within [0, 1]"),
            Self::InvalidDivisor => write!(f, "divisor must be positive"),
            Self::Overflow => write!(f, "decimal overflow"),
        }
    }
}

impl std::error::Error for AmountError {}

fn parse_decimal(s: &str) -> Result<Decimal, AmountError> {
    Decimal::from_str(s).map_err(|_| AmountError::InvalidDecimal(s.to_owned()))
}

fn validate_price(value: Decimal) -> Result<(), AmountError> {
    if value <= Decimal::ZERO {
        Err(AmountError::NonPositivePrice)
    } else {
        Ok(())
    }
}

fn validate_non_negative(value: Decimal) -> Result<(), AmountError> {
    if value < Decimal::ZERO {
        Err(AmountError::NegativeQuantity)
    } else {
        Ok(())
    }
}

fn validate_any(_: Decimal) -> Result<(), AmountError> {
    Ok(())
}

fn validate_ratio(value: Decimal) -> Result<(), AmountError> {
    if value < Decimal::ZERO || value > Decimal::ONE {
        Err(AmountError::RatioOutOfRange)
    } else {
        Ok(())
    }
}

macro_rules! decimal_newtype {
    ($(#[$attr:meta])* $name:ident, $validate:expr) => {
        $(#[$attr])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Decimal);

        impl $name {
            /// 从已解析的十进制构造，执行该类型的合法性校验。
            pub fn new(value: Decimal) -> Result<Self, AmountError> {
                let validate: fn(Decimal) -> Result<(), AmountError> = $validate;
                validate(value)?;
                Ok(Self(value))
            }

            /// 取出底层十进制值。
            pub fn get(self) -> Decimal {
                self.0
            }

            /// 同单位 checked 加法，溢出或结果不合法时返回错误。
            pub fn checked_add(self, rhs: Self) -> Result<Self, AmountError> {
                let sum = self.0.checked_add(rhs.0).ok_or(AmountError::Overflow)?;
                Self::new(sum)
            }

            /// 同单位 checked 减法，溢出或结果不合法时返回错误。
            pub fn checked_sub(self, rhs: Self) -> Result<Self, AmountError> {
                let diff = self.0.checked_sub(rhs.0).ok_or(AmountError::Overflow)?;
                Self::new(diff)
            }

            /// checked 除以一个正的十进制标量，除零/非正/溢出返回错误。
            pub fn checked_div(self, rhs: Decimal) -> Result<Self, AmountError> {
                if rhs <= Decimal::ZERO {
                    return Err(AmountError::InvalidDivisor);
                }
                let quotient = self.0.checked_div(rhs).ok_or(AmountError::Overflow)?;
                Self::new(quotient)
            }
        }

        impl FromStr for $name {
            type Err = AmountError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(parse_decimal(s)?)
            }
        }

        impl TryFrom<Decimal> for $name {
            type Error = AmountError;

            fn try_from(value: Decimal) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0.to_string())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct OnlyStr;

                impl<'v> Visitor<'v> for OnlyStr {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(f, "a decimal string")
                    }

                    fn visit_str<E: de::Error>(self, value: &str) -> Result<$name, E> {
                        $name::from_str(value).map_err(E::custom)
                    }
                }

                deserializer.deserialize_str(OnlyStr)
            }
        }
    };
}

decimal_newtype!(
    /// 价格（计价币/基础币），必须为正。
    Price,
    validate_price
);
decimal_newtype!(
    /// 基础币数量，非负。
    BaseQty,
    validate_non_negative
);
decimal_newtype!(
    /// 计价币金额，非负。
    QuoteAmount,
    validate_non_negative
);
decimal_newtype!(
    /// 原始费用资产数量，币种保存在费用事实中，非负。
    AssetAmount,
    validate_non_negative
);
decimal_newtype!(
    /// 已实现损益（计价币），允许负数。
    QuotePnl,
    validate_any
);
decimal_newtype!(
    /// 利润留币比例，范围 `[0, 1]`。
    RetentionRatio,
    validate_ratio
);

/// 价格向上对齐到 `tick` 的整数倍；按步长运算，不以小数位数替代。
pub fn align_price_up(price: Price, tick: Price) -> Result<Price, AmountError> {
    let tick_value = tick.get();
    if tick_value <= Decimal::ZERO {
        return Err(AmountError::InvalidDivisor);
    }
    let units = price
        .get()
        .checked_div(tick_value)
        .ok_or(AmountError::Overflow)?
        .ceil();
    let aligned = units.checked_mul(tick_value).ok_or(AmountError::Overflow)?;
    Price::new(aligned)
}

/// 数量向下对齐到 `step` 的整数倍；按步长运算，不以小数位数替代。
pub fn align_qty_down(qty: BaseQty, step: BaseQty) -> Result<BaseQty, AmountError> {
    let step_value = step.get();
    if step_value <= Decimal::ZERO {
        return Err(AmountError::InvalidDivisor);
    }
    let units = qty
        .get()
        .checked_div(step_value)
        .ok_or(AmountError::Overflow)?
        .floor();
    let aligned = units.checked_mul(step_value).ok_or(AmountError::Overflow)?;
    BaseQty::new(aligned)
}

fn validate_sell_ratio(value: Decimal) -> Result<(), AmountError> {
    if value <= Decimal::ZERO || value > Decimal::ONE {
        Err(AmountError::RatioOutOfRange)
    } else {
        Ok(())
    }
}
decimal_newtype!(
    /// 固定卖出数量比例，范围 (0, 1]，与旧利润留币比例无关。
    SellRatio,
    validate_sell_ratio
);
