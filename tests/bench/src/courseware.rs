//! Courseware on Mithaq 0.2.

use mithaq::prelude::*;

#[store(keeper = postgres)]
pub struct Courseware;

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct StudentId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct CourseId(pub String);

#[derive(Stored, Clone, Debug, PartialEq, Eq)]
#[stored(fresh)]
pub struct EnrollmentId(pub String);

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum AddCourseRefuse {
    NoSeat,
}

#[derive(Debug, PartialEq, Eq, Rejection)]
pub enum Refuse {
    NoStudent,
    NoCourse,
    NoSeat,
}

#[kind(in = Courseware, stored_as = "cw_student", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Student {
    #[key]
    pub id: StudentId,
    pub name: String,
}

#[kind(in = Courseware, stored_as = "cw_course", ids = fresh)]
#[check(capacity >= 0, refuses = Refuse::NoSeat)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Course {
    #[key]
    pub id: CourseId,
    pub name: String,
    pub capacity: i64,
}

#[kind(in = Courseware, stored_as = "cw_enrollment", ids = fresh)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    #[key]
    pub id: EnrollmentId,
    #[reference(to = Student)]
    pub student_id: StudentId,
    #[reference(to = Course)]
    pub course_id: CourseId,
}

// ---------------------------------------------------------------- add_course

#[derive(Request)]
pub struct AddCourse {
    pub id: CourseId,
    pub name: String,
    pub capacity: i64,
}

#[deed]
pub fn add_course(world: &World<Courseware>, req: AddCourse) -> Result<(), AddCourseRefuse> {
    world.insert(Course::new().id(req.id).name(req.name).capacity(req.capacity));
    Ok(())
}

// ---------------------------------------------------------------- register

#[derive(Request)]
pub struct Register {
    pub id: StudentId,
    pub name: String,
}

#[deed]
pub fn register(world: &World<Courseware>, req: Register) -> Result<(), Never> {
    world.insert(Student::new().id(req.id).name(req.name));
    Ok(())
}

// ---------------------------------------------------------------- enroll

#[derive(Request)]
pub struct Enroll {
    pub student: StudentId,
    pub course: CourseId,
    /// `new_id ()`
    pub id: EnrollmentId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Enrolled {
    pub enrolled: bool,
}

#[deed]
pub fn enroll(world: &World<Courseware>, req: Enroll) -> Result<Enrolled, Refuse> {
    let student = world.require(Student::key(req.student), Refuse::NoStudent)?;
    let crse = world.require(Course::key(req.course), Refuse::NoCourse)?;
    let s_c_enrs = world.get(Enrollment::filter(|e| e.student_id == req.student && e.course_id == req.course));
    if crse.capacity > 0 && s_c_enrs.is_empty() {
        world.insert(Enrollment::new().id(req.id).student_id(student.id).course_id(crse.id));
        world.update(crse, |c| c.capacity -= 1);
        Ok(rec!(Enrolled { enrolled: true }))
    } else {
        Ok(rec!(Enrolled { enrolled: false }))
    }
}

// ---------------------------------------------------------------- cancel_course

#[derive(Request)]
pub struct CancelCourse {
    pub course: CourseId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Cancelled {
    pub cancelled: bool,
}

#[deed]
pub fn cancel_course(world: &World<Courseware>, req: CancelCourse) -> Result<Cancelled, Never> {
    let c_enrs = world.get(Enrollment::filter(|e| e.course_id == req.course));
    if c_enrs.is_empty() {
        world.delete(Course::key(req.course));
        Ok(rec!(Cancelled { cancelled: true }))
    } else {
        Ok(rec!(Cancelled { cancelled: false }))
    }
}

// ---------------------------------------------------------------- deregister

#[derive(Request)]
pub struct Deregister {
    pub student: StudentId,
}

#[derive(Answer, Debug, PartialEq, Eq)]
pub struct Deregistered {
    pub deregistered: bool,
}

#[deed]
pub fn deregister(world: &World<Courseware>, req: Deregister) -> Result<Deregistered, Never> {
    let s_enrs = world.get(Enrollment::filter(|e| e.student_id == req.student));
    if s_enrs.is_empty() {
        world.delete(Student::key(req.student));
        Ok(rec!(Deregistered { deregistered: true }))
    } else {
        Ok(rec!(Deregistered { deregistered: false }))
    }
}

app! {
    pub Courseware {
        kinds: [Student, Course, Enrollment],
        deeds: [add_course, register, enroll, cancel_course, deregister],
    }
}

/// The Courseware catalog.
pub fn catalog() -> mithaq::inspect::Catalog {
    Courseware::catalog()
}
