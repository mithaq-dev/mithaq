//! The lock matrix: four deeds that hold a kind at four levels, four deeds that write it in four
//! forms. `tests/lock_matrix.rs` checks every pair, alone and whole.
//!
//! | holder | what it holds of `Article` while it decides |
//! |---|---|
//! | `hold_whole` | every article (`Article::whole().exclusive()`) |
//! | `hold_group` | the articles of one owner (`Article::group(req.owner)`, the `#[group]` field) |
//! | `hold_key` | one article (`world.hold(Article::key(req.article))`) |
//! | `hold_code` | the articles with one code: a selection pinned by `==`, whose group lock is derived |
//!
//! | writer | its write of `Article` |
//! |---|---|
//! | `put_article` | an insert |
//! | `set_article` | a set of a field by key |
//! | `drop_article` | a delete by key |
//! | `clear_article` | a delete of a selection (`world.delete(Article::filter(..))`) |
//!
//! Each holder records what it read in a `Total`, so its decision rests on the lock; a writer the
//! planner gives no conflicting lock is refused with `writerNotLocked`.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Records;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct ArticleId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct TotalId(pub String);

/// `articles`: held at four levels.
#[kind(in = Records, stored_as = "articles", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    #[key]
    pub id: ArticleId,
    #[group]
    pub owner: i64,
    pub code: String,
    pub quantity: i64,
}

/// `totals`: what a holder read.
#[kind(in = Records, stored_as = "totals", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Total {
    #[key]
    pub id: TotalId,
    pub value: i64,
}

/// Every refusal of the matrix's deeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    Taken,
    Gone,
}

/// Counts the articles above a quantity, holding every article.
#[derive(Request)]
pub struct HoldWhole {
    pub total: TotalId,
    pub min: i64,
}

#[deed]
pub fn hold_whole(world: &World<Records>, req: HoldWhole) -> Result<(), Refuse> {
    let above = world.lock(Article::all()).filter(|s| s.quantity > req.min);
    world.insert(Total::new().id(req.total).value(above.len()));
    Ok(())
}

/// Counts an owner's articles above a quantity, holding the owner's articles.
#[derive(Request)]
pub struct HoldGroup {
    pub total: TotalId,
    pub owner: i64,
    pub min: i64,
}

#[deed]
pub fn hold_group(world: &World<Records>, req: HoldGroup) -> Result<(), Refuse> {
    let own = world.lock(Article::group(req.owner));
    let above = own.filter(|s| s.quantity > req.min);
    world.insert(Total::new().id(req.total).value(above.len()));
    Ok(())
}

/// Records one article's quantity, holding that article.
#[derive(Request)]
pub struct HoldKey {
    pub total: TotalId,
    pub article: ArticleId,
}

#[deed]
pub fn hold_key(world: &World<Records>, req: HoldKey) -> Result<(), Refuse> {
    let _ = world.hold(Article::key(req.article));
    let article = world.require(Article::key(req.article), Refuse::Gone)?;
    world.insert(Total::new().id(req.total).value(article.quantity));
    Ok(())
}

/// Records that no article has the code, holding the code's articles.
#[derive(Request)]
pub struct HoldCode {
    pub total: TotalId,
    pub code: String,
}

#[deed]
pub fn hold_code(world: &World<Records>, req: HoldCode) -> Result<(), Refuse> {
    let found = world.get(Article::filter(|s| s.code == req.code));
    world.ensure(found.is_empty(), Refuse::Taken)?;
    world.insert(Total::new().id(req.total).value(0));
    Ok(())
}

/// Inserts an article.
#[derive(Request)]
pub struct PutArticle {
    pub article: ArticleId,
    pub owner: i64,
    pub code: String,
    pub quantity: i64,
}

#[deed]
pub fn put_article(world: &World<Records>, req: PutArticle) -> Result<(), Refuse> {
    world.insert(Article::new().id(req.article).owner(req.owner).code(req.code).quantity(req.quantity));
    Ok(())
}

/// Sets an article's quantity, by key.
#[derive(Request)]
pub struct SetArticle {
    pub article: ArticleId,
    pub quantity: i64,
}

#[deed]
pub fn set_article(world: &World<Records>, req: SetArticle) -> Result<(), Refuse> {
    let article = world.require(Article::key(req.article), Refuse::Gone)?;
    world.update(article, |a| a.quantity.set(req.quantity));
    Ok(())
}

/// Deletes an article, by key.
#[derive(Request)]
pub struct DropArticle {
    pub article: ArticleId,
}

#[deed]
pub fn drop_article(world: &World<Records>, req: DropArticle) -> Result<(), Refuse> {
    world.delete(Article::key(req.article));
    Ok(())
}

/// Deletes an owner's articles of one quantity.
#[derive(Request)]
pub struct ClearArticle {
    pub owner: i64,
    pub quantity: i64,
}

#[deed]
pub fn clear_article(world: &World<Records>, req: ClearArticle) -> Result<(), Refuse> {
    world.delete(Article::filter(|s| s.owner == req.owner && s.quantity == req.quantity));
    Ok(())
}

app! {
    pub Records {
        kinds: [Article, Total],
        deeds: [hold_whole, hold_group, hold_key, hold_code, put_article, set_article, drop_article, clear_article],
    }
}

/// The case's catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Records::catalog()
}
