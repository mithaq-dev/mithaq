//! Feature cases: for one feature of the checker each, the smallest deeds that need it. A case is
//! a module with its kinds, its deeds and its catalog; `schema.sql` holds every case's tables.
//!
//! `miq test mithaq-features` exports the cases, checks them and compares the answers with
//! `expect.json`; `tests/` holds each case's negative control and its run on Postgres, and
//! `tests/races` its forced-order races.

use mithaq::prelude::*;

pub mod booking_refund;
pub mod copied_value;
pub mod count_own_writes;
pub mod insert_from_selection;
pub mod list_compare_delete;
pub mod lock_matrix;
pub mod name_per_owner;
pub mod nullable_lock;
pub mod one_marked;
pub mod parent_lock_children;
/// Written with the deprecated `OutboxEntry`, pinned by `golden/pay_for_booking.miq`.
#[allow(deprecated)]
pub mod pay_for_booking;
pub mod pay_for_booking_send;
pub mod unique_name;
pub mod whole_lock;

/// The cases' records: one Postgres database (`schema.sql`).
pub struct Records;
impl Arena for Records {
    const NAME: &'static str = "Records";
}

/// Each kind's table.
pub const TABLES: &[(&str, &str)] = &[
    ("Parent", "parents"),
    ("Part", "parts"),
    ("Wallet", "wallets"),
    ("Coupon", "coupons"),
    ("Booking", "bookings"),
    ("Room", "rooms"),
    ("Member", "members"),
    ("Guest", "guests"),
    ("Entry", "entries"),
    ("Course", "courses"),
    ("Seat", "seats"),
    ("Venue", "venues"),
    ("Order", "orders"),
    ("Customer", "customers"),
    ("Notice", "notices"),
    ("Account", "accounts"),
    ("Label", "labels"),
    ("Schedule", "schedules"),
    ("Slot", "slots"),
    ("Receipt", "receipts"),
    ("Article", "articles"),
    ("Total", "totals"),
    ("Holder", "holders"),
    ("Note", "notes"),
    ("Payment", "payments"),
];

/// The tables.
pub const SCHEMA: &str = include_str!("../schema.sql");
