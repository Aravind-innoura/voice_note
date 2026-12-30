//! Who may use the tablets: names, roles, passwords and logins. They are in the file
//! `people.json`, which the server and the commands can both change.

use crate::audio::{UserError, user};
use crate::models::hex;
use crate::store::{random_hex, replace_safely};
use anyhow::{Context, Result};
use aws_lc_rs::pbkdf2;
use chrono::Utc;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A login ends after a shift, or earlier if the tablet is not used.
pub const SHIFT_HOURS: i64 = 12;
const IDLE: Duration = Duration::from_secs(60 * 60);
const MIN_PASSWORD: usize = 10;
/// As OWASP recommends for PBKDF2 with SHA-256.
const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
/// After this many wrong passwords in a row, a login must wait.
const TRIES: u32 = 5;
const WAIT: Duration = Duration::from_secs(60);

/// Each role can also do what the ones before it can.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Takes statements, and sees only their own.
    Recorder,
    /// Reads and searches all statements.
    Investigator,
    /// Manages people.
    Manager,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub login: String,
    pub name: String,
    pub role: Role,
    pub active: bool,
    /// Someone else knows the password, so it must be changed first.
    pub temporary: bool,
    salt: String,
    password: String,
    #[serde(default)]
    sessions: Vec<Session>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// SHA-256, so that a stolen file or backup opens nothing.
    hash: String,
    until: i64,
}

/// Who sent a request.
#[derive(Debug, Clone)]
pub struct Who {
    /// Empty if the server asks for no login.
    pub login: String,
    pub name: String,
    pub role: Role,
}

pub enum LoggedIn {
    Yes(String),
    /// The password is right, but a new one is needed.
    ChangePassword,
}

pub struct People {
    path: PathBuf,
    /// Wrong passwords in a row for a login, and the time of the last.
    wrong: Mutex<HashMap<String, (u32, Instant)>>,
    /// When each session was last used, since the server started.
    seen: Mutex<HashMap<String, Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sha(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn scramble(password: &str, salt: &str) -> String {
    let mut out = [0; 32];
    let kind = pbkdf2::PBKDF2_HMAC_SHA256;
    pbkdf2::derive(kind, ROUNDS, salt.as_bytes(), password.as_bytes(), &mut out);
    hex(&out)
}

pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn temporary_password() -> String {
    let r = random_hex(6);
    format!("{}-{}-{}", &r[..4], &r[4..8], &r[8..])
}

impl Person {
    fn set_password(&mut self, password: &str, temporary: bool) -> Result<(), UserError> {
        if password.chars().count() < MIN_PASSWORD {
            user(format!(
                "A password needs at least {MIN_PASSWORD} characters."
            ))?;
        }
        if password.len() > 200 {
            user("That password is too long.")?;
        }
        self.salt = random_hex(16);
        self.password = scramble(password, &self.salt);
        self.temporary = temporary;
        self.sessions.clear();
        Ok(())
    }
}

impl People {
    pub fn new(data: &Path) -> Self {
        Self {
            path: data.join("people.json"),
            wrong: Mutex::default(),
            seen: Mutex::default(),
        }
    }

    pub fn list(&self) -> Result<Vec<Person>> {
        match fs::read(&self.path) {
            Ok(data) => serde_json::from_slice(&data)
                .with_context(|| format!("{} is damaged", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).with_context(|| format!("can't read {}", self.path.display())),
        }
    }

    /// Change the file. The lock keeps the server and a command from doing it together.
    fn change<T>(&self, f: impl FnOnce(&mut Vec<Person>) -> Result<T>) -> Result<T> {
        let lock = File::create(self.path.with_extension("lock"))?;
        lock.lock()?;
        let mut people = self.list()?;
        let done = f(&mut people)?;
        replace_safely(&self.path, &serde_json::to_vec_pretty(&people)?)?;
        Ok(done)
    }

    /// True until there is someone who can add the others.
    pub fn needs_manager(&self) -> Result<bool> {
        Ok(!has_manager(&self.list()?))
    }

    /// Add someone. Returns a password for the first login, unless one is given.
    pub fn add(
        &self,
        login: &str,
        name: &str,
        role: Role,
        password: Option<&str>,
    ) -> Result<String> {
        let (login, name) = (login.trim().to_lowercase(), name.trim().to_string());
        let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-_".contains(c);
        if !(2..=30).contains(&login.len()) || !login.chars().all(good) {
            user("A login has 2 to 30 letters, digits, dots or dashes, without spaces.")?;
        }
        if name.is_empty() || name.len() > 200 {
            user("Enter the full name.")?;
        }
        let first = password.map_or_else(temporary_password, String::from);
        self.change(|people| {
            // Sealed statements name people for years, so nobody gets an old login or
            // name, not even that of someone who has left
            if people.iter().any(|p| p.login == login) {
                user("That login is taken, now or in the past. Choose another.")?;
            }
            if people
                .iter()
                .any(|p| p.name.to_lowercase() == name.to_lowercase())
            {
                user("Someone has that name already. Add something to tell them apart.")?;
            }
            let mut person = Person {
                login,
                name,
                role,
                active: true,
                temporary: false,
                salt: String::new(),
                password: String::new(),
                sessions: Vec::new(),
            };
            person.set_password(&first, password.is_none())?;
            people.push(person);
            Ok(())
        })?;
        Ok(first)
    }

    /// The first manager chooses their own password.
    pub fn add_first_manager(&self, login: &str, name: &str, password: &str) -> Result<()> {
        if !self.needs_manager()? {
            user("There is a manager already. Log in instead.")?;
        }
        self.add(login, name, Role::Manager, Some(password))?;
        Ok(())
    }

    /// Change a role, or turn a login off or on. Ends the sessions of that person.
    pub fn update(&self, login: &str, role: Option<Role>, active: Option<bool>) -> Result<()> {
        self.change(|people| {
            let p = find(people, login)?;
            p.role = role.unwrap_or(p.role);
            p.active = active.unwrap_or(p.active);
            p.sessions.clear();
            if !has_manager(people) {
                user("There must be at least one manager.")?;
            }
            Ok(())
        })
    }

    /// Give someone a new password for one login.
    pub fn reset(&self, login: &str) -> Result<String> {
        let password = temporary_password();
        self.change(|people| Ok(find(people, login)?.set_password(&password, true)?))?;
        lock(&self.wrong).remove(login);
        Ok(password)
    }

    /// Count a wrong password or code, and slow down whoever guesses.
    pub fn guarded<T>(&self, name: &str, check: impl FnOnce() -> Result<Option<T>>) -> Result<T> {
        // Held while the password is checked, so guesses don't run side by side
        let mut wrong = lock(&self.wrong);
        wrong.retain(|_, (_, last)| last.elapsed() < WAIT * 10);
        if let Some((n, last)) = wrong.get(name)
            && *n >= TRIES
            && last.elapsed() < WAIT
        {
            user("Too many wrong tries. Wait a minute, then try again.")?;
        }
        if let Some(done) = check()? {
            wrong.remove(name);
            return Ok(done);
        }
        // A bound, for someone who sends many names
        if wrong.len() < 10_000 || wrong.contains_key(name) {
            let entry = wrong.entry(name.into());
            let entry = entry.or_insert((0, Instant::now()));
            *entry = (entry.0 + 1, Instant::now());
        }
        user("The login or the password is not right.")?
    }

    pub fn log_in(&self, login: &str, password: &str, new: Option<&str>) -> Result<LoggedIn> {
        let login = login.trim().to_lowercase();
        let person = self.guarded(&login, || {
            let people = self.list()?;
            let person = people.into_iter().find(|p| p.login == login && p.active);
            // Takes the same time if there is nobody with this login
            let salt = person.as_ref().map_or("", |p| &p.salt);
            let hash = scramble(password, salt);
            Ok(person.filter(|p| same(&p.password, &hash)))
        })?;
        if new.is_none() && person.temporary {
            return Ok(LoggedIn::ChangePassword);
        }
        if new == Some(password) {
            user("The new password must be different.")?;
        }
        let token = random_hex(32);
        self.change(|people| {
            let p = find(people, &login)?;
            if p.password != person.password || !p.active {
                user("The login or the password is not right.")?; // changed just now
            }
            if let Some(new) = new {
                p.set_password(new, false)?;
            }
            let now = Utc::now().timestamp();
            p.sessions.retain(|s| s.until > now);
            p.sessions.push(Session {
                hash: sha(&token),
                until: now + SHIFT_HOURS * 3600,
            });
            Ok(())
        })?;
        Ok(LoggedIn::Yes(token))
    }

    /// The person with this session, if it has not ended.
    pub fn who(&self, token: &str) -> Result<Option<Who>> {
        if token.is_empty() {
            return Ok(None);
        }
        let hash = sha(token);
        let now = Utc::now().timestamp();
        let found = self.list()?.into_iter().find(|p| {
            let valid = |s: &Session| s.until > now && same(&s.hash, &hash);
            p.active && p.sessions.iter().any(valid)
        });
        let Some(p) = found else { return Ok(None) };
        let mut seen = lock(&self.seen);
        let last = seen.get(&hash);
        if last.is_some_and(|t| t.elapsed() > IDLE) {
            drop(seen);
            self.log_out(token)?;
            return Ok(None);
        }
        seen.insert(hash, Instant::now());
        Ok(Some(Who {
            login: p.login,
            name: p.name,
            role: p.role,
        }))
    }

    pub fn log_out(&self, token: &str) -> Result<()> {
        let hash = sha(token);
        self.change(|people| {
            for p in people {
                p.sessions.retain(|s| s.hash != hash);
            }
            Ok(())
        })?;
        lock(&self.seen).remove(&hash);
        Ok(())
    }
}

fn has_manager(people: &[Person]) -> bool {
    people.iter().any(|p| p.active && p.role == Role::Manager)
}

fn find<'a>(people: &'a mut [Person], login: &str) -> Result<&'a mut Person, UserError> {
    let found = people.iter_mut().find(|p| p.login == login);
    found.ok_or_else(|| UserError("There is nobody with that login.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins_roles_and_passwords() {
        let dir = tempfile::tempdir().unwrap();
        let p = People::new(dir.path());
        assert!(p.needs_manager().unwrap());
        assert!(p.add_first_manager("sara", "S. Rahman", "short").is_err());
        p.add_first_manager("Sara ", "S. Rahman", "long enough")
            .unwrap();
        assert!(p.add_first_manager("x2", "X", "long enough").is_err());

        let first = p.add("anil", "A. Kumar", Role::Recorder, None).unwrap();
        for (login, name) in [("anil", "B"), ("b b", "B"), ("b", "B"), ("bo", "a. kumar")] {
            assert!(p.add(login, name, Role::Recorder, None).is_err(), "{login}");
        }
        // The password that the manager saw opens nothing until it is changed
        assert!(matches!(
            p.log_in("anil", &first, None).unwrap(),
            LoggedIn::ChangePassword
        ));
        assert!(p.log_in("anil", &first, Some(&first)).is_err());
        let LoggedIn::Yes(token) = p.log_in("anil", &first, Some("my own words")).unwrap() else {
            panic!("not logged in")
        };
        let who = p.who(&token).unwrap().unwrap();
        assert_eq!((who.name.as_str(), who.role), ("A. Kumar", Role::Recorder));
        assert!(p.who("x").unwrap().is_none());
        let file = fs::read_to_string(dir.path().join("people.json")).unwrap();
        assert!(!file.contains(&token) && !file.contains("my own words"));

        // Another process, such as a command, sees and changes the same people
        People::new(dir.path())
            .update("anil", Some(Role::Investigator), None)
            .unwrap();
        assert!(p.who(&token).unwrap().is_none(), "the old role still works");
        p.update("anil", None, Some(false)).unwrap();
        assert!(p.log_in("anil", "my own words", None).is_err());
        assert!(p.update("sara", None, Some(false)).is_err(), "no manager");
        assert!(p.update("sara", Some(Role::Recorder), None).is_err());
    }

    #[test]
    fn guessing_is_slowed_down_for_that_login_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = People::new(dir.path());
        p.add_first_manager("sara", "S", "long enough").unwrap();
        p.add("anil", "A", Role::Recorder, Some("long enough"))
            .unwrap();
        for _ in 0..TRIES {
            assert!(p.log_in("anil", "wrong", None).is_err());
        }
        let e = p.log_in("anil", "long enough", None).err().unwrap();
        assert!(e.to_string().contains("Too many"));
        assert!(p.log_in("sara", "long enough", None).is_ok());
        p.reset("anil").unwrap();
        let e = p.log_in("anil", "wrong", None).err().unwrap();
        assert!(!e.to_string().contains("Too many"));
    }

    #[test]
    fn a_tablet_that_is_not_used_is_logged_out() {
        let dir = tempfile::tempdir().unwrap();
        let p = People::new(dir.path());
        p.add_first_manager("sara", "S", "long enough").unwrap();
        let LoggedIn::Yes(token) = p.log_in("sara", "long enough", None).unwrap() else {
            panic!("not logged in")
        };
        assert!(p.who(&token).unwrap().is_some());
        let long_ago = Instant::now().checked_sub(IDLE + WAIT);
        let Some(long_ago) = long_ago else { return }; // started an hour ago
        lock(&p.seen).insert(sha(&token), long_ago);
        assert!(p.who(&token).unwrap().is_none());
        assert!(p.who(&token).unwrap().is_none(), "it came back");
    }
}
