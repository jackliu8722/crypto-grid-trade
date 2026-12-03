//! 标准 REST 事实到纯规划器的转换；不执行请求或编排轮询。
use crate::{AdapterError, FillPage, OrderSnapshot};
use grid_core::fees::FeeAsset;
use grid_core::model::amount::AssetAmount;
use grid_core::model::state::OrderStatus;
use grid_core::polling::{ObservedOrder, PollingStatus, RawFee, RawFill};

impl OrderSnapshot {
    /// pages 为按游标顺序取得的连续页；最后一页未完成则继续等待。
    /// 不把缺费用、缺分页或查询错误转换成零成交。
    pub fn to_polling(&self, pages: &[FillPage]) -> Result<ObservedOrder, AdapterError> {
        let mut fills = vec![];
        for (index, page) in pages.iter().enumerate() {
            if page.complete != page.next_cursor.is_none()
                || (page.complete && index + 1 != pages.len())
            {
                return Err(AdapterError::InvalidOrder(
                    "inconsistent fill pagination".into(),
                ));
            }
            if index > 0
                && let (Some(previous), Some(next)) =
                    (&pages[index - 1].next_cursor, &page.next_cursor)
                && previous == next
            {
                return Err(AdapterError::InvalidOrder(
                    "fill cursor did not advance".into(),
                ));
            }
            for fill in &page.fills {
                if fill.fill_key.account != self.key.account
                    || fill.fill_key.instrument != self.key.instrument
                    || fill.fill_key.client_order_id != self.key.client_order_id
                {
                    return Err(AdapterError::InvalidOrder("foreign order fill".into()));
                }
                let fee = fill
                    .fee
                    .as_ref()
                    .map(|fee| {
                        let asset = match &fee.asset {
                            FeeAsset::Base => self.key.instrument.base_asset.clone(),
                            FeeAsset::Quote => self.key.instrument.quote_asset.clone(),
                            FeeAsset::Third(asset) => asset.clone(),
                        };
                        if asset.is_empty() {
                            return Err(AdapterError::InvalidOrder("missing fee asset".into()));
                        }
                        Ok(RawFee {
                            asset,
                            amount: AssetAmount::new(fee.amount).map_err(|_| {
                                AdapterError::InvalidOrder("invalid raw fee".into())
                            })?,
                        })
                    })
                    .transpose()?;
                fills.push(RawFill {
                    key: fill.fill_key.clone(),
                    qty: fill.qty,
                    quote: fill.quote,
                    fee,
                });
            }
        }
        let status = match self.status {
            OrderStatus::Unconfirmed => PollingStatus::Unknown,
            OrderStatus::Open => PollingStatus::Open,
            OrderStatus::PartiallyFilled => PollingStatus::PartiallyFilled,
            OrderStatus::Filled => PollingStatus::Filled,
            OrderStatus::Canceled => PollingStatus::Canceled,
            OrderStatus::Expired => PollingStatus::Expired,
            OrderStatus::Rejected => PollingStatus::Rejected,
        };
        Ok(ObservedOrder {
            key: self.key.clone(),
            status,
            cumulative_qty: self.filled_qty,
            cumulative_quote: self.cumulative_quote,
            fills,
            details_complete: pages.last().is_some_and(|page| page.complete),
        })
    }
}
