-- The benchmarks' own tables, in a database of their own.
-- Primary keys and the one unique key (SmallBank's CustomerID) only: no foreign key and no CHECK,
-- so what keeps the benchmarks' invariants and the order numbers is the deeds' protection, not Postgres's.

-- SmallBank
CREATE TABLE sb_account (name text PRIMARY KEY, customer_id int8 NOT NULL UNIQUE);
CREATE TABLE sb_savings (customer_id int8 PRIMARY KEY, balance int8 NOT NULL);
CREATE TABLE sb_checking (customer_id int8 PRIMARY KEY, balance int8 NOT NULL);

-- Courseware
CREATE TABLE cw_student (id uuid PRIMARY KEY, name text NOT NULL);
CREATE TABLE cw_course (id uuid PRIMARY KEY, name text NOT NULL, capacity int8 NOT NULL);
CREATE TABLE cw_enrollment (id uuid PRIMARY KEY, student_id uuid NOT NULL, course_id uuid NOT NULL);
CREATE INDEX cw_enrollment_student ON cw_enrollment (student_id);
CREATE INDEX cw_enrollment_course ON cw_enrollment (course_id);

-- TPC-C (clause 1.3; money in cents, rates in hundredths of a percent)
CREATE TABLE tpcc_warehouse (w_id int8 PRIMARY KEY, w_name text NOT NULL, w_tax int8 NOT NULL, w_ytd int8 NOT NULL);
CREATE TABLE tpcc_district (d_w_id int8, d_id int8, d_name text NOT NULL, d_tax int8 NOT NULL, d_ytd int8 NOT NULL, d_next_o_id int8 NOT NULL, PRIMARY KEY (d_w_id, d_id));
CREATE TABLE tpcc_customer (c_w_id int8, c_d_id int8, c_id int8, c_first text NOT NULL, c_middle text NOT NULL, c_last text NOT NULL, c_credit text NOT NULL, c_discount int8 NOT NULL, c_balance int8 NOT NULL, c_ytd_payment int8 NOT NULL, c_payment_cnt int8 NOT NULL, c_delivery_cnt int8 NOT NULL, c_data text NOT NULL, PRIMARY KEY (c_w_id, c_d_id, c_id));
CREATE INDEX tpcc_customer_last ON tpcc_customer (c_w_id, c_d_id, c_last, c_first);
CREATE TABLE tpcc_history (h_id uuid PRIMARY KEY, h_c_id int8, h_c_d_id int8, h_c_w_id int8, h_d_id int8, h_w_id int8, h_date timestamptz, h_amount int8, h_data text);
CREATE TABLE tpcc_new_order (no_w_id int8, no_d_id int8, no_o_id int8, PRIMARY KEY (no_w_id, no_d_id, no_o_id));
CREATE TABLE tpcc_order (o_w_id int8, o_d_id int8, o_id int8, o_c_id int8 NOT NULL, o_entry_d timestamptz NOT NULL, o_carrier_id int8, o_ol_cnt int8 NOT NULL, o_all_local int8 NOT NULL, PRIMARY KEY (o_w_id, o_d_id, o_id));
CREATE INDEX tpcc_order_customer ON tpcc_order (o_w_id, o_d_id, o_c_id, o_id);
CREATE TABLE tpcc_order_line (ol_w_id int8, ol_d_id int8, ol_o_id int8, ol_number int8, ol_i_id int8 NOT NULL, ol_supply_w_id int8 NOT NULL, ol_delivery_d timestamptz, ol_quantity int8 NOT NULL, ol_amount int8 NOT NULL, ol_dist_info text NOT NULL, PRIMARY KEY (ol_w_id, ol_d_id, ol_o_id, ol_number));
CREATE TABLE tpcc_item (i_id int8 PRIMARY KEY, i_name text NOT NULL, i_price int8 NOT NULL, i_data text NOT NULL);
CREATE TABLE tpcc_stock (s_w_id int8, s_i_id int8, s_quantity int8 NOT NULL, s_dist_01 text NOT NULL, s_dist_02 text NOT NULL, s_dist_03 text NOT NULL, s_dist_04 text NOT NULL, s_dist_05 text NOT NULL, s_dist_06 text NOT NULL, s_dist_07 text NOT NULL, s_dist_08 text NOT NULL, s_dist_09 text NOT NULL, s_dist_10 text NOT NULL, s_ytd int8 NOT NULL, s_order_cnt int8 NOT NULL, s_remote_cnt int8 NOT NULL, s_data text NOT NULL, PRIMARY KEY (s_w_id, s_i_id));
