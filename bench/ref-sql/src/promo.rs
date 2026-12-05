//! A hot promotion, written the traditional way: one row holds the promotion's cap and its uses,
//! and every buyer redeems against that row. The same three [`Mode`]s as the venue desk.
//!
//! Two invariants: no more uses than the cap, and the row's `used` equals the uses there are.

use tokio_postgres::{Client, Error};

use crate::uuid_text::Id;
use crate::{begin, finish, Mode, Outcome, Refusal};

/// The tables. Primary keys only, as in the venue desk.
pub const SCHEMA: &str = "
CREATE TABLE promos (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL);
CREATE TABLE promo_uses (id uuid PRIMARY KEY, promo_id int8 NOT NULL);
";

/// The invariants, each as a query that returns the number of violations: uses beyond the cap,
/// and promotions whose `used` is not the number of their uses.
pub const INVARIANTS: &[(&str, &str)] = &[
    ("P1 uses past the cap", "SELECT coalesce(sum(greatest((SELECT count(*) FROM promo_uses u WHERE u.promo_id = p.id) - p.cap, 0)), 0)::int8 FROM promos p"),
    ("P2 counter off", "SELECT count(*) FROM promos p WHERE p.used <> (SELECT count(*) FROM promo_uses u WHERE u.promo_id = p.id)"),
];

/// Takes one use of `promo`, recorded under `id`; refused `CouponSpent` at the cap.
pub async fn redeem(db: &mut Client, mode: Mode, id: Id, promo: i64) -> Result<Outcome<()>, Error> {
    let tx = begin(db, mode).await?;
    let lock = mode.lock();
    let out = async {
        let Some(r) = tx.query_opt(&format!("SELECT cap, used FROM promos WHERE id = $1{lock}"), &[&promo]).await? else { return Ok(Err(Refusal::NoCoupon)) };
        let (cap, used): (i64, i64) = (r.get(0), r.get(1));
        if used >= cap {
            return Ok(Err(Refusal::CouponSpent));
        }
        tx.execute("UPDATE promos SET used = used + 1 WHERE id = $1", &[&promo]).await?;
        tx.execute("INSERT INTO promo_uses (id, promo_id) VALUES ($1::text::uuid, $2)", &[&id.0, &promo]).await?;
        Ok(Ok(()))
    }
    .await?;
    finish(tx, out).await
}

/// Gives a use back: deletes it and lowers the promotion's `used`.
pub async fn refund(db: &mut Client, mode: Mode, id: Id) -> Result<Outcome<()>, Error> {
    let tx = begin(db, mode).await?;
    let out = async {
        // DELETE … RETURNING decides the race between two refunds of one use in every mode
        let Some(r) = tx.query_opt("DELETE FROM promo_uses WHERE id = $1::text::uuid RETURNING promo_id", &[&id.0]).await? else { return Ok(Err(Refusal::NoBooking)) };
        let promo: i64 = r.get(0);
        tx.execute("UPDATE promos SET used = used - 1 WHERE id = $1", &[&promo]).await?;
        Ok(Ok(()))
    }
    .await?;
    finish(tx, out).await
}
