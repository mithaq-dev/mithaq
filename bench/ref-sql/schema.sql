-- The venue desk's tables. Primary keys only: no unique index on (room_id, day), no CHECK and no
-- foreign key. What keeps the invariants below is therefore the application's concurrency control,
-- which is the thing being compared.
--
--   I1  no two bookings share a room and a day
--   I2  for every coupon: used <= cap, and used = the number of bookings that hold it
--   I3  no wallet balance is negative
--   I4  money is conserved: sum(wallets.balance) + sum(bookings.paid) = everything ever paid in

CREATE TABLE users    (id int8 PRIMARY KEY, name text NOT NULL);
CREATE TABLE wallets  (user_id int8 PRIMARY KEY, balance int8 NOT NULL);
CREATE TABLE rooms    (id int8 PRIMARY KEY, name text NOT NULL, price int8 NOT NULL, open boolean NOT NULL);
CREATE TABLE coupons  (id int8 PRIMARY KEY, cap int8 NOT NULL, used int8 NOT NULL, amount_off int8 NOT NULL);
CREATE TABLE bookings (id uuid PRIMARY KEY, room_id int8 NOT NULL, day int8 NOT NULL, user_id int8 NOT NULL,
                       paid int8 NOT NULL, coupon_id int8);
CREATE INDEX bookings_room_day ON bookings (room_id, day);
CREATE INDEX bookings_coupon ON bookings (coupon_id);
