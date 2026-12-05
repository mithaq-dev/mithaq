-- The feature cases' tables. Primary keys only: what keeps a case's invariants is the deeds'
-- concurrency control, which is the thing being tested.

-- nullable_lock
--   N1  for every parent: count <= cap
--   N2  for every parent: count = the number of parts that name it
CREATE TABLE parents (id int8 PRIMARY KEY, cap int8 NOT NULL, count int8 NOT NULL);
CREATE TABLE parts   (id uuid PRIMARY KEY, parent_id int8);

-- booking_refund
--   B1  for every wallet: balance >= 0
--   B2  for every coupon: used <= cap
CREATE TABLE wallets  (user_id int8 PRIMARY KEY, balance int8 NOT NULL);
CREATE TABLE coupons  (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL);
CREATE TABLE bookings (id uuid PRIMARY KEY, user_id int8 NOT NULL, paid int8 NOT NULL, coupon_id int8);

-- one_marked
--   M1  at most one room is marked
CREATE TABLE rooms (id uuid PRIMARY KEY, active bool NOT NULL, marked bool NOT NULL);

-- unique_name
--   U1  no two members hold one name
CREATE TABLE members (id uuid PRIMARY KEY, name text);

-- whole_lock
--   W1  for every entry: count = its guest's count when the raise committed
CREATE TABLE guests  (id uuid PRIMARY KEY, code text NOT NULL, count int8 NOT NULL);
CREATE TABLE entries (id uuid PRIMARY KEY, guest uuid NOT NULL, count int8 NOT NULL);

-- count_own_writes
--   C1  after a request: the course's count = the number of its high seats the request read
CREATE TABLE courses (id uuid PRIMARY KEY, count int8);
CREATE TABLE seats   (id uuid PRIMARY KEY, course uuid NOT NULL, number int8 NOT NULL, high bool);

-- copied_value
--   V1  for every order: amount = 100 * its venue's price when the order committed
CREATE TABLE venues (id uuid PRIMARY KEY, name text NOT NULL, price int8 NOT NULL);
CREATE TABLE orders (id uuid PRIMARY KEY, amount int8 NOT NULL);
--   V2  for every customer: orders = the number of orders taken for the customer
CREATE TABLE customers (id uuid PRIMARY KEY, orders int8 NOT NULL);

-- list_compare_delete
--   L1  a notice marked again after a round listed it stays
CREATE TABLE notices (id uuid PRIMARY KEY, mark int8 NOT NULL);

-- name_per_owner
--   O1  no two labels of one owner share a name
CREATE TABLE accounts (id uuid PRIMARY KEY);
CREATE TABLE labels   (id uuid PRIMARY KEY, owner uuid NOT NULL, name text NOT NULL);

-- parent_lock_children
--   P1  no two notes of one holder share a title
CREATE TABLE holders (id uuid PRIMARY KEY);
CREATE TABLE notes   (id uuid PRIMARY KEY, holder uuid NOT NULL, title text NOT NULL);

-- insert_from_selection
--   S1  for every receipt: count = its schedule's count when the copy committed
CREATE TABLE schedules (id uuid PRIMARY KEY, count int8 NOT NULL);
CREATE TABLE slots     (id uuid PRIMARY KEY, schedule uuid NOT NULL, number int8 NOT NULL);
CREATE TABLE receipts  (id uuid PRIMARY KEY, number int8 NOT NULL, count int8 NOT NULL);

-- lock_matrix (checked pair by pair in tests/lock_matrix.rs; no invariant of its own)
CREATE TABLE articles (id uuid PRIMARY KEY, owner int8 NOT NULL, code text NOT NULL, quantity int8 NOT NULL);
CREATE TABLE totals   (id uuid PRIMARY KEY, value int8 NOT NULL);
