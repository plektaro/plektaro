// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who may do what with a repository: organisations, their members and teams, collaborators, and private
//! repositories – kept in the server's database with the accounts.
//!
//! An owner is a person or an organisation; both share one namespace of handles. Someone's permission on a repository
//! is the highest of:
//! - **admin** for the person who owns it, and for the owners of the organisation that owns it;
//! - **read** for every member of that organisation (GitHub's default base permission – OPEN: a base permission per
//!   organisation);
//! - what a team of that organisation gives its members on it (every repository, or those added to the team);
//! - what the repository gives a collaborator;
//! - **read** for everyone, without a login too, if the repository is not private.
//!
//! A private repository is not there for someone without a permission on it: it is not listed, and asking for it
//! answers as for one that does not exist.

use plektaro_core::{Repo, name};
use serde::{Deserialize, Serialize};

use crate::{
    AppError, Git, GitError,
    accounts::{AccountError, Accounts, new_handle, now},
    database::with_pool,
};

/// What someone may do with a repository; each includes the ones before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    /// Clone and fetch.
    Read,
    /// Push.
    Write,
    /// Change its settings and who may do what with it.
    Admin,
}

impl Permission {
    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::Read => "read",
            Permission::Write => "write",
            Permission::Admin => "admin",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "read" => Ok(Permission::Read),
            "write" => Ok(Permission::Write),
            "admin" => Ok(Permission::Admin),
            other => Err(sqlx::Error::Decode(format!("not a permission: {other}").into())),
        }
    }
}

/// Someone's place in an organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Reads every repository of the organisation and makes new ones.
    Member,
    /// Also administers the organisation and all its repositories.
    Owner,
}

impl Role {
    /// How the database and the API write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Owner => "owner",
        }
    }

    fn parse(text: &str) -> Result<Self, sqlx::Error> {
        match text {
            "member" => Ok(Role::Member),
            "owner" => Ok(Role::Owner),
            other => Err(sqlx::Error::Decode(format!("not a role: {other}").into())),
        }
    }
}

/// An organisation: an owner of repositories that people share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Org {
    pub handle: String,
    /// Its name, to show.
    pub name: Option<String>,
}

/// A member of an organisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub handle: String,
    pub role: Role,
}

/// A team of an organisation: a permission for its members, on every repository of the organisation or on some.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub name: String,
    pub permission: Permission,
    /// Whether it has every repository of the organisation, those made later too; otherwise those in `repos`.
    pub all_repos: bool,
    /// The handles of its members.
    pub members: Vec<String>,
    /// The names of its repositories, if not all.
    pub repos: Vec<String>,
}

/// A repository as the server keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub owner: String,
    pub name: String,
    /// Only those with a permission on it see it.
    pub private: bool,
}

impl RepoInfo {
    /// The repository's names.
    pub fn repo(&self) -> Repo {
        Repo { owner: self.owner.clone(), name: self.name.clone() }
    }
}

/// Someone given a permission on one repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collaborator {
    pub handle: String,
    pub permission: Permission,
}

/// Whether a handle is a person's or an organisation's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Person,
    Org,
}

/// Rows of two texts: a team and a member or repository.
type Pairs = Vec<(String, String)>;

fn unique(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.is_unique_violation())
}

impl Accounts {
    async fn kind(&self, handle: &str) -> Result<Option<Kind>, AccountError> {
        let kind: Option<String> = with_pool!(self.database(), pool => {
            sqlx::query_scalar("SELECT kind FROM plektaro_accounts WHERE handle = $1").bind(handle).fetch_optional(pool).await?
        });
        Ok(kind.map(|kind| if kind == "org" { Kind::Org } else { Kind::Person }))
    }

    /// Fails unless `handle` is a person's.
    async fn person(&self, handle: &str) -> Result<(), AccountError> {
        match self.kind(handle).await? {
            Some(Kind::Person) => Ok(()),
            Some(Kind::Org) => Err(AccountError::NotPerson(handle.into())),
            None => Err(AccountError::NoAccount(handle.into())),
        }
    }

    /// Fails unless `handle` is an organisation's.
    async fn is_org(&self, handle: &str) -> Result<(), AccountError> {
        match self.kind(handle).await? {
            Some(Kind::Org) => Ok(()),
            _ => Err(AccountError::NoOrg(handle.into())),
        }
    }

    // Organisations.

    /// Makes an organisation; `by` is its first owner.
    pub async fn create_org(&self, by: &str, handle: &str, title: Option<&str>) -> Result<Org, AccountError> {
        let handle = new_handle(handle)?;
        self.person(by).await?;
        let created = now();
        let made: Result<(), sqlx::Error> = with_pool!(self.database(), pool => {
            async {
                let mut tx = pool.begin().await?;
                sqlx::query("INSERT INTO plektaro_accounts (handle, name, kind, created) VALUES ($1, $2, 'org', $3)")
                    .bind(&handle).bind(title).bind(created).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO plektaro_org_members (org, handle, role, created) VALUES ($1, $2, 'owner', $3)")
                    .bind(&handle).bind(by).bind(created).execute(&mut *tx).await?;
                tx.commit().await
            }.await
        });
        match made {
            Ok(()) => Ok(Org { handle, name: title.map(str::to_owned) }),
            Err(error) if unique(&error) => Err(AccountError::Taken(handle)),
            Err(error) => Err(error.into()),
        }
    }

    /// The organisation with this handle.
    pub async fn org(&self, handle: &str) -> Result<Org, AccountError> {
        let row: Option<(String, Option<String>)> = with_pool!(self.database(), pool => {
            sqlx::query_as("SELECT handle, name FROM plektaro_accounts WHERE handle = $1 AND kind = 'org'")
                .bind(handle).fetch_optional(pool).await?
        });
        row.map(|(handle, name)| Org { handle, name }).ok_or_else(|| AccountError::NoOrg(handle.into()))
    }

    /// The organisations `handle` is a member of, and their role in each, ordered by handle.
    pub async fn orgs_of(&self, handle: &str) -> Result<Vec<(Org, Role)>, AccountError> {
        let rows: Vec<(String, Option<String>, String)> = with_pool!(self.database(), pool => {
            sqlx::query_as(
                "SELECT a.handle, a.name, m.role FROM plektaro_org_members m JOIN plektaro_accounts a ON a.handle = m.org
                 WHERE m.handle = $1 ORDER BY a.handle",
            )
            .bind(handle).fetch_all(pool).await?
        });
        rows.into_iter().map(|(handle, name, role)| Ok((Org { handle, name }, Role::parse(&role)?))).collect()
    }

    /// The role of `handle` in `org`, if they are a member.
    pub async fn role(&self, org: &str, handle: &str) -> Result<Option<Role>, AccountError> {
        let role: Option<String> = with_pool!(self.database(), pool => {
            sqlx::query_scalar("SELECT role FROM plektaro_org_members WHERE org = $1 AND handle = $2")
                .bind(org).bind(handle).fetch_optional(pool).await?
        });
        Ok(role.map(|role| Role::parse(&role)).transpose()?)
    }

    /// Fails unless `by` has at least `role` in `org`; someone outside it does not see it.
    async fn require_role(&self, by: Option<&str>, org: &str, role: Role) -> Result<(), AccountError> {
        self.is_org(org).await?;
        let has = match by {
            Some(by) => self.role(org, by).await?,
            None => None,
        };
        match has {
            Some(has) if has >= role => Ok(()),
            Some(_) => Err(AccountError::Forbidden(format!("only the owners of {org} may do this"))),
            None => Err(AccountError::NoOrg(org.into())),
        }
    }

    /// The members of an organisation, ordered by handle – for its members.
    pub async fn members(&self, by: Option<&str>, org: &str) -> Result<Vec<Member>, AccountError> {
        self.require_role(by, org, Role::Member).await?;
        let rows: Vec<(String, String)> = with_pool!(self.database(), pool => {
            sqlx::query_as("SELECT handle, role FROM plektaro_org_members WHERE org = $1 ORDER BY handle")
                .bind(org).fetch_all(pool).await?
        });
        rows.into_iter().map(|(handle, role)| Ok(Member { handle, role: Role::parse(&role)? })).collect()
    }

    /// Makes `handle` a member of `org` with `role`, or changes their role – for the organisation's owners. Its last
    /// owner stays one.
    pub async fn set_member(&self, by: &str, org: &str, handle: &str, role: Role) -> Result<Member, AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        self.person(handle).await?;
        let done: Result<bool, sqlx::Error> = with_pool!(self.database(), pool => {
            async {
                let mut tx = pool.begin().await?;
                // Holds the organisation's row until the end, so that two changes at once cannot both take its last owner
                // away: a write lock on SQLite, a row lock on PostgreSQL.
                sqlx::query("UPDATE plektaro_accounts SET kind = kind WHERE handle = $1").bind(org).execute(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO plektaro_org_members (org, handle, role, created) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (org, handle) DO UPDATE SET role = excluded.role",
                )
                .bind(org).bind(handle).bind(role.as_str()).bind(now()).execute(&mut *tx).await?;
                let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM plektaro_org_members WHERE org = $1 AND role = 'owner'")
                    .bind(org).fetch_one(&mut *tx).await?;
                if owners == 0 {
                    return Ok(false);
                }
                tx.commit().await?;
                Ok(true)
            }.await
        });
        match done? {
            true => Ok(Member { handle: handle.into(), role }),
            false => Err(AccountError::LastOwner(org.into())),
        }
    }

    /// Takes `handle` out of `org` and its teams – for its owners, and for the member themself. Its last owner stays.
    pub async fn remove_member(&self, by: &str, org: &str, handle: &str) -> Result<(), AccountError> {
        if by != handle {
            self.require_role(Some(by), org, Role::Owner).await?;
        } else {
            self.require_role(Some(by), org, Role::Member).await?;
        }
        let done: Result<Option<bool>, sqlx::Error> = with_pool!(self.database(), pool => {
            async {
                let mut tx = pool.begin().await?;
                // Holds the organisation's row until the end, so that two changes at once cannot both take its last owner
                // away: a write lock on SQLite, a row lock on PostgreSQL.
                sqlx::query("UPDATE plektaro_accounts SET kind = kind WHERE handle = $1").bind(org).execute(&mut *tx).await?;
                let removed = sqlx::query("DELETE FROM plektaro_org_members WHERE org = $1 AND handle = $2")
                    .bind(org).bind(handle).execute(&mut *tx).await?.rows_affected();
                if removed == 0 {
                    return Ok(None);
                }
                let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM plektaro_org_members WHERE org = $1 AND role = 'owner'")
                    .bind(org).fetch_one(&mut *tx).await?;
                if owners == 0 {
                    return Ok(Some(false));
                }
                tx.commit().await?;
                Ok(Some(true))
            }.await
        });
        match done? {
            Some(true) => Ok(()),
            Some(false) => Err(AccountError::LastOwner(org.into())),
            None => Err(AccountError::NotMember(handle.into(), org.into())),
        }
    }

    // Teams.

    /// The teams of an organisation, ordered by name – for its members.
    pub async fn teams(&self, by: Option<&str>, org: &str) -> Result<Vec<Team>, AccountError> {
        self.require_role(by, org, Role::Member).await?;
        let (teams, members, repos): (Vec<(String, String, bool)>, Pairs, Pairs) = with_pool!(self.database(), pool => {(
            sqlx::query_as("SELECT name, permission, all_repos FROM plektaro_teams WHERE org = $1 ORDER BY name")
                .bind(org).fetch_all(pool).await?,
            sqlx::query_as("SELECT team, handle FROM plektaro_team_members WHERE org = $1 ORDER BY handle")
                .bind(org).fetch_all(pool).await?,
            sqlx::query_as("SELECT team, name FROM plektaro_team_repos WHERE org = $1 ORDER BY name")
                .bind(org).fetch_all(pool).await?,
        )});
        teams
            .into_iter()
            .map(|(team, permission, all_repos)| {
                let of = |rows: &[(String, String)]| rows.iter().filter(|r| r.0 == team).map(|r| r.1.clone()).collect();
                Ok(Team {
                    permission: Permission::parse(&permission)?,
                    all_repos,
                    members: of(&members),
                    repos: of(&repos),
                    name: team,
                })
            })
            .collect()
    }

    /// One team of an organisation – for its members.
    pub async fn team(&self, by: Option<&str>, org: &str, team: &str) -> Result<Team, AccountError> {
        let teams = self.teams(by, org).await?;
        teams.into_iter().find(|t| t.name == team).ok_or_else(|| AccountError::NoTeam(team.into()))
    }

    /// Makes a team, or changes its permission and whether it has every repository – for the organisation's owners.
    pub async fn put_team(
        &self,
        by: &str,
        org: &str,
        team: &str,
        permission: Permission,
        all_repos: bool,
    ) -> Result<Team, AccountError> {
        let team = name(team)?;
        self.require_role(Some(by), org, Role::Owner).await?;
        with_pool!(self.database(), pool => {
            sqlx::query(
                "INSERT INTO plektaro_teams (org, name, permission, all_repos, created) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (org, name) DO UPDATE SET permission = excluded.permission, all_repos = excluded.all_repos",
            )
            .bind(org).bind(&team).bind(permission.as_str()).bind(all_repos).bind(now()).execute(pool).await?;
        });
        self.team(Some(by), org, &team).await
    }

    /// Removes a team – for the organisation's owners.
    pub async fn remove_team(&self, by: &str, org: &str, team: &str) -> Result<(), AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        let removed = with_pool!(self.database(), pool => {
            sqlx::query("DELETE FROM plektaro_teams WHERE org = $1 AND name = $2").bind(org).bind(team).execute(pool).await?.rows_affected()
        });
        if removed == 0 {
            return Err(AccountError::NoTeam(team.into()));
        }
        Ok(())
    }

    /// Adds a member of the organisation to a team – for its owners.
    pub async fn add_team_member(&self, by: &str, org: &str, team: &str, handle: &str) -> Result<Team, AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        self.team(Some(by), org, team).await?;
        if self.role(org, handle).await?.is_none() {
            return Err(AccountError::NotMember(handle.into(), org.into()));
        }
        with_pool!(self.database(), pool => {
            sqlx::query("INSERT INTO plektaro_team_members (org, team, handle) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(org).bind(team).bind(handle).execute(pool).await?;
        });
        self.team(Some(by), org, team).await
    }

    /// Takes someone out of a team – for the organisation's owners.
    pub async fn remove_team_member(
        &self,
        by: &str,
        org: &str,
        team: &str,
        handle: &str,
    ) -> Result<Team, AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        self.team(Some(by), org, team).await?;
        with_pool!(self.database(), pool => {
            sqlx::query("DELETE FROM plektaro_team_members WHERE org = $1 AND team = $2 AND handle = $3")
                .bind(org).bind(team).bind(handle).execute(pool).await?;
        });
        self.team(Some(by), org, team).await
    }

    /// Gives a team one more repository of the organisation – for its owners.
    pub async fn add_team_repo(&self, by: &str, org: &str, team: &str, repo: &str) -> Result<Team, AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        self.team(Some(by), org, team).await?;
        let added = with_pool!(self.database(), pool => {
            sqlx::query("INSERT INTO plektaro_team_repos (org, team, name) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(org).bind(team).bind(repo).execute(pool).await.map(|_| ())
        });
        match added {
            Err(sqlx::Error::Database(error)) if error.is_foreign_key_violation() => {
                return Err(AccountError::NoRepo(org.into(), repo.into()));
            }
            other => other?,
        }
        self.team(Some(by), org, team).await
    }

    /// Takes a repository from a team – for the organisation's owners.
    pub async fn remove_team_repo(&self, by: &str, org: &str, team: &str, repo: &str) -> Result<Team, AccountError> {
        self.require_role(Some(by), org, Role::Owner).await?;
        self.team(Some(by), org, team).await?;
        with_pool!(self.database(), pool => {
            sqlx::query("DELETE FROM plektaro_team_repos WHERE org = $1 AND team = $2 AND name = $3")
                .bind(org).bind(team).bind(repo).execute(pool).await?;
        });
        self.team(Some(by), org, team).await
    }

    // Repositories.

    /// The repository, as the server keeps it, if it has it.
    async fn repo_info(&self, repo: &Repo) -> Result<Option<RepoInfo>, AccountError> {
        let private: Option<bool> = with_pool!(self.database(), pool => {
            sqlx::query_scalar("SELECT private FROM plektaro_repos WHERE owner = $1 AND name = $2")
                .bind(&repo.owner).bind(&repo.name).fetch_optional(pool).await?
        });
        Ok(private.map(|private| RepoInfo { owner: repo.owner.clone(), name: repo.name.clone(), private }))
    }

    /// What `who` (an account's handle, or no one) may do with `repo`; none if it may not even see it, or the server
    /// does not have it.
    pub async fn permission(&self, who: Option<&str>, repo: &Repo) -> Result<Option<Permission>, AccountError> {
        let Some(info) = self.repo_info(repo).await? else { return Ok(None) };
        let base = (!info.private).then_some(Permission::Read);
        let Some(who) = who else { return Ok(base) };
        if who == repo.owner {
            return Ok(Some(Permission::Admin));
        }
        let granted: Vec<String> = with_pool!(self.database(), pool => {
            sqlx::query_scalar(
                "SELECT CASE role WHEN 'owner' THEN 'admin' ELSE 'read' END FROM plektaro_org_members
                  WHERE org = $1 AND handle = $2
                 UNION ALL
                 SELECT t.permission FROM plektaro_teams t
                  JOIN plektaro_team_members m ON m.org = t.org AND m.team = t.name
                  WHERE t.org = $1 AND m.handle = $2 AND (t.all_repos OR EXISTS (
                      SELECT 1 FROM plektaro_team_repos r WHERE r.org = t.org AND r.team = t.name AND r.name = $3))
                 UNION ALL
                 SELECT permission FROM plektaro_collaborators WHERE owner = $1 AND name = $3 AND handle = $2",
            )
            .bind(&repo.owner).bind(who).bind(&repo.name).fetch_all(pool).await?
        });
        let mut best = base;
        for permission in granted {
            best = best.max(Some(Permission::parse(&permission)?));
        }
        Ok(best)
    }

    /// Fails unless `by` may do `needed` with `repo`; a repository they may not see is not there.
    pub async fn require(&self, by: Option<&str>, repo: &Repo, needed: Permission) -> Result<RepoInfo, AccountError> {
        match self.permission(by, repo).await? {
            Some(has) if has >= needed => Ok(self
                .repo_info(repo)
                .await?
                .ok_or_else(|| AccountError::NoRepo(repo.owner.clone(), repo.name.clone()))?),
            Some(_) => Err(AccountError::Forbidden(format!(
                "this needs the permission {} on {}/{}",
                needed.as_str(),
                repo.owner,
                repo.name
            ))),
            None => Err(AccountError::NoRepo(repo.owner.clone(), repo.name.clone())),
        }
    }

    /// The repositories `who` (or no one) may see, ordered by owner and name.
    pub async fn visible_repos(&self, who: Option<&str>) -> Result<Vec<RepoInfo>, AccountError> {
        let rows: Vec<(String, String, bool)> = with_pool!(self.database(), pool => {
            sqlx::query_as(
                "SELECT owner, name, private FROM plektaro_repos r
                  WHERE NOT private OR owner = $1
                     OR EXISTS (SELECT 1 FROM plektaro_org_members m WHERE m.org = r.owner AND m.handle = $1)
                     OR EXISTS (SELECT 1 FROM plektaro_collaborators c
                                 WHERE c.owner = r.owner AND c.name = r.name AND c.handle = $1)
                  ORDER BY owner, name",
            )
            .bind(who).fetch_all(pool).await?
        });
        Ok(rows.into_iter().map(|(owner, name, private)| RepoInfo { owner, name, private }).collect())
    }

    /// Makes an empty repository of `owner` – `by` themself, or an organisation they are a member of.
    pub async fn create_repo(
        &self,
        git: &Git,
        by: &str,
        owner: &str,
        repo_name: &str,
        private: bool,
    ) -> Result<RepoInfo, AppError> {
        let repo = Repo::new(owner, repo_name)?;
        self.person(by).await?;
        if by != owner {
            self.require_role(Some(by), owner, Role::Member).await.map_err(|error| match error {
                AccountError::NoOrg(_) => AccountError::Forbidden(format!("{by} may not make repositories of {owner}")),
                other => other,
            })?;
        }
        let inserted = with_pool!(self.database(), pool => {
            sqlx::query("INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)")
                .bind(&repo.owner).bind(&repo.name).bind(private).bind(now()).execute(pool).await.map(|_| ())
        });
        match inserted {
            Ok(_) => {}
            Err(error) if unique(&error) => return Err(AccountError::RepoExists(repo.owner, repo.name).into()),
            Err(error) => return Err(AccountError::from(error).into()),
        }
        if let Err(error) = git.create_repo(&repo.owner, &repo.name).await {
            with_pool!(self.database(), pool => {
                sqlx::query("DELETE FROM plektaro_repos WHERE owner = $1 AND name = $2")
                    .bind(&repo.owner).bind(&repo.name).execute(pool).await.map_err(AccountError::from)?;
            });
            return Err(error);
        }
        Ok(RepoInfo { owner: repo.owner, name: repo.name, private })
    }

    /// Takes the repositories on disk that the server does not know yet – from before it kept them in its database –
    /// as public ones. Not one whose import did not get as far as to say who may see it: it stays out of sight.
    pub async fn adopt(&self, git: &Git) -> Result<usize, AppError> {
        let mut adopted = 0;
        for repo in &git.repositories.list().map_err(GitError::from)? {
            if git.repositories.half_converted(repo) {
                eprintln!(
                    "plektaro: the conversion of {0}/{1} did not finish: stop the server and run plektaro convert {0}/{1}",
                    repo.owner, repo.name
                );
            }
            if git.repositories.unsettled(repo) {
                let known: i64 = with_pool!(self.database(), pool => {
                    sqlx::query_scalar("SELECT COUNT(*) FROM plektaro_repos WHERE owner = $1 AND name = $2")
                        .bind(&repo.owner).bind(&repo.name).fetch_one(pool).await.map_err(AccountError::from)?
                });
                match known {
                    0 => eprintln!(
                        "plektaro: the import of {}/{} did not finish: import it again",
                        repo.owner, repo.name
                    ),
                    _ => git.repositories.settle(repo)?,
                }
                continue;
            }
            adopted += with_pool!(self.database(), pool => {
                sqlx::query(
                    "INSERT INTO plektaro_repos (owner, name, private, created) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (owner, name) DO NOTHING",
                )
                .bind(&repo.owner).bind(&repo.name).bind(false).bind(now()).execute(pool).await
                .map_err(AccountError::from)?.rows_affected()
            });
        }
        Ok(adopted as usize)
    }

    /// Makes a repository private or public – for its admins.
    pub async fn set_private(&self, by: &str, repo: &Repo, private: bool) -> Result<RepoInfo, AccountError> {
        self.require(Some(by), repo, Permission::Admin).await?;
        with_pool!(self.database(), pool => {
            sqlx::query("UPDATE plektaro_repos SET private = $3 WHERE owner = $1 AND name = $2")
                .bind(&repo.owner).bind(&repo.name).bind(private).execute(pool).await?;
        });
        Ok(RepoInfo { owner: repo.owner.clone(), name: repo.name.clone(), private })
    }

    /// The collaborators of a repository, ordered by handle – for its admins.
    pub async fn collaborators(&self, by: &str, repo: &Repo) -> Result<Vec<Collaborator>, AccountError> {
        self.require(Some(by), repo, Permission::Admin).await?;
        let rows: Vec<(String, String)> = with_pool!(self.database(), pool => {
            sqlx::query_as("SELECT handle, permission FROM plektaro_collaborators WHERE owner = $1 AND name = $2 ORDER BY handle")
                .bind(&repo.owner).bind(&repo.name).fetch_all(pool).await?
        });
        rows.into_iter()
            .map(|(handle, permission)| Ok(Collaborator { handle, permission: Permission::parse(&permission)? }))
            .collect()
    }

    /// Gives a person a permission on a repository, or changes it – for its admins.
    pub async fn set_collaborator(
        &self,
        by: &str,
        repo: &Repo,
        handle: &str,
        permission: Permission,
    ) -> Result<Collaborator, AccountError> {
        self.require(Some(by), repo, Permission::Admin).await?;
        self.person(handle).await?;
        with_pool!(self.database(), pool => {
            sqlx::query(
                "INSERT INTO plektaro_collaborators (owner, name, handle, permission, created) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (owner, name, handle) DO UPDATE SET permission = excluded.permission",
            )
            .bind(&repo.owner).bind(&repo.name).bind(handle).bind(permission.as_str()).bind(now()).execute(pool).await?;
        });
        Ok(Collaborator { handle: handle.into(), permission })
    }

    /// Takes a collaborator's permission away – for the repository's admins, and for the collaborator themself.
    pub async fn remove_collaborator(&self, by: &str, repo: &Repo, handle: &str) -> Result<(), AccountError> {
        let needed = if by == handle { Permission::Read } else { Permission::Admin };
        self.require(Some(by), repo, needed).await?;
        let removed = with_pool!(self.database(), pool => {
            sqlx::query("DELETE FROM plektaro_collaborators WHERE owner = $1 AND name = $2 AND handle = $3")
                .bind(&repo.owner).bind(&repo.name).bind(handle).execute(pool).await?.rows_affected()
        });
        if removed == 0 {
            return Err(AccountError::NotCollaborator(handle.into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Workspace};

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("plektaro-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    /// What every database must do with organisations, teams and private repositories.
    async fn exercise(accounts: &Accounts, git: &Git) {
        let read = Some(Permission::Read);
        for handle in ["ada", "lin", "sam", "kim"] {
            accounts.create(handle, None, None).await.unwrap();
        }
        let notes = accounts.create_repo(git, "ada", "ada", "notes", false).await.unwrap();
        let diary = accounts.create_repo(git, "ada", "ada", "diary", true).await.unwrap();
        assert!(matches!(
            accounts.create_repo(git, "ada", "ada", "notes", true).await,
            Err(AppError::Account(AccountError::RepoExists(..)))
        ));
        assert!(matches!(
            accounts.create_repo(git, "lin", "ada", "x", false).await,
            Err(AppError::Account(AccountError::Forbidden(_)))
        ));
        assert_eq!(accounts.permission(None, &notes.repo()).await.unwrap(), read);
        assert_eq!(accounts.permission(Some("lin"), &notes.repo()).await.unwrap(), read);
        assert_eq!(accounts.permission(Some("ada"), &diary.repo()).await.unwrap(), Some(Permission::Admin));
        assert_eq!(accounts.permission(Some("lin"), &diary.repo()).await.unwrap(), None);
        assert_eq!(accounts.permission(None, &Repo::new("ada", "none").unwrap()).await.unwrap(), None);
        let seen =
            |list: Vec<RepoInfo>| list.into_iter().map(|r| format!("{}/{}", r.owner, r.name)).collect::<Vec<_>>();
        assert_eq!(seen(accounts.visible_repos(None).await.unwrap()), ["ada/notes"]);
        assert_eq!(seen(accounts.visible_repos(Some("ada")).await.unwrap()), ["ada/diary", "ada/notes"]);

        // Collaborators.
        assert!(matches!(
            accounts.set_collaborator("lin", &diary.repo(), "lin", Permission::Admin).await,
            Err(AccountError::NoRepo(..))
        ));
        accounts.set_collaborator("ada", &diary.repo(), "lin", Permission::Write).await.unwrap();
        assert_eq!(accounts.permission(Some("lin"), &diary.repo()).await.unwrap(), Some(Permission::Write));
        assert_eq!(seen(accounts.visible_repos(Some("lin")).await.unwrap()), ["ada/diary", "ada/notes"]);
        assert!(matches!(accounts.collaborators("lin", &diary.repo()).await, Err(AccountError::Forbidden(_))));
        assert_eq!(accounts.collaborators("ada", &diary.repo()).await.unwrap().len(), 1);
        accounts.remove_collaborator("lin", &diary.repo(), "lin").await.unwrap();
        assert_eq!(accounts.permission(Some("lin"), &diary.repo()).await.unwrap(), None);

        // An organisation: its handle is taken for people too, it has no login.
        let org = accounts.create_org("ada", "falk", Some("Falk")).await.unwrap();
        assert_eq!(org.handle, "falk");
        assert!(matches!(accounts.create_org("lin", "falk", None).await, Err(AccountError::Taken(_))));
        assert!(matches!(accounts.create_org("lin", "ada", None).await, Err(AccountError::Taken(_))));
        assert!(matches!(accounts.create_org("lin", "api", None).await, Err(AccountError::Reserved(_))));
        assert!(matches!(accounts.create("falk", None, None).await, Err(AccountError::Taken(_))));
        assert!(matches!(accounts.get("falk").await, Err(AccountError::NoAccount(_))));
        assert!(matches!(accounts.add_token("falk", "x").await, Err(AccountError::NoAccount(_))));
        assert!(!accounts.list().await.unwrap().iter().any(|a| a.handle == "falk"));
        assert!(matches!(accounts.create_org("falk", "other", None).await, Err(AccountError::NotPerson(_))));

        // Members: lin reads, sam is outside.
        accounts.set_member("ada", "falk", "lin", Role::Member).await.unwrap();
        assert!(matches!(
            accounts.set_member("lin", "falk", "sam", Role::Member).await,
            Err(AccountError::Forbidden(_))
        ));
        assert!(matches!(accounts.members(Some("sam"), "falk").await, Err(AccountError::NoOrg(_))));
        let site = accounts.create_repo(git, "lin", "falk", "site", true).await.unwrap();
        let ops = accounts.create_repo(git, "ada", "falk", "ops", true).await.unwrap();
        assert!(matches!(
            accounts.create_repo(git, "sam", "falk", "x", false).await,
            Err(AppError::Account(AccountError::Forbidden(_)))
        ));
        assert_eq!(accounts.permission(Some("ada"), &site.repo()).await.unwrap(), Some(Permission::Admin));
        assert_eq!(accounts.permission(Some("lin"), &site.repo()).await.unwrap(), read);
        assert_eq!(accounts.permission(Some("sam"), &site.repo()).await.unwrap(), None);
        assert_eq!(accounts.permission(None, &site.repo()).await.unwrap(), None);

        // Teams.
        accounts.put_team("ada", "falk", "web", Permission::Write, false).await.unwrap();
        assert!(matches!(
            accounts.add_team_member("ada", "falk", "web", "sam").await,
            Err(AccountError::NotMember(..))
        ));
        accounts.add_team_member("ada", "falk", "web", "lin").await.unwrap();
        assert_eq!(accounts.permission(Some("lin"), &site.repo()).await.unwrap(), read, "the team has no repository");
        let team = accounts.add_team_repo("ada", "falk", "web", "site").await.unwrap();
        assert_eq!(
            (team.members.as_slice(), team.repos.as_slice()),
            (&["lin".to_owned()][..], &["site".to_owned()][..])
        );
        assert!(matches!(accounts.add_team_repo("ada", "falk", "web", "none").await, Err(AccountError::NoRepo(..))));
        assert_eq!(accounts.permission(Some("lin"), &site.repo()).await.unwrap(), Some(Permission::Write));
        assert_eq!(accounts.permission(Some("lin"), &ops.repo()).await.unwrap(), read);
        accounts.put_team("ada", "falk", "web", Permission::Admin, true).await.unwrap();
        assert_eq!(accounts.permission(Some("lin"), &ops.repo()).await.unwrap(), Some(Permission::Admin));
        assert_eq!(accounts.teams(Some("lin"), "falk").await.unwrap().len(), 1);

        // The last owner stays; who leaves leaves the teams.
        assert!(matches!(
            accounts.set_member("ada", "falk", "ada", Role::Member).await,
            Err(AccountError::LastOwner(_))
        ));
        assert!(matches!(accounts.remove_member("ada", "falk", "ada").await, Err(AccountError::LastOwner(_))));
        assert_eq!(accounts.role("falk", "ada").await.unwrap(), Some(Role::Owner));
        accounts.remove_member("lin", "falk", "lin").await.unwrap();
        assert_eq!(accounts.permission(Some("lin"), &site.repo()).await.unwrap(), None);
        assert!(accounts.team(Some("ada"), "falk", "web").await.unwrap().members.is_empty());
        assert!(matches!(accounts.remove_member("ada", "falk", "lin").await, Err(AccountError::NotMember(..))));
        accounts.set_member("ada", "falk", "kim", Role::Owner).await.unwrap();
        accounts.set_member("kim", "falk", "ada", Role::Member).await.unwrap();
        assert_eq!(accounts.orgs_of("ada").await.unwrap(), [(org, Role::Member)]);

        // Public and private again.
        assert!(matches!(accounts.set_private("ada", &site.repo(), false).await, Err(AccountError::Forbidden(_))));
        accounts.set_private("kim", &site.repo(), false).await.unwrap();
        assert_eq!(accounts.permission(None, &site.repo()).await.unwrap(), read);
        accounts.remove_team("kim", "falk", "web").await.unwrap();
        assert!(matches!(accounts.team(Some("kim"), "falk", "web").await, Err(AccountError::NoTeam(_))));

        // Repositories from before are adopted as public ones, once.
        let old = git.create_repo("old", "thing").await.unwrap();
        assert_eq!(accounts.adopt(git).await.unwrap(), 1);
        assert_eq!(accounts.adopt(git).await.unwrap(), 0);
        assert_eq!(accounts.permission(None, &old).await.unwrap(), read);

        // Not what an import left that was killed before it said who may see it: that may be private.
        let half = git.create_repo("old", "half").await.unwrap();
        let mark = git.repositories.find(&half).unwrap().join("plektaro-unsettled");
        std::fs::write(&mark, "").unwrap();
        assert_eq!(accounts.adopt(git).await.unwrap(), 0);
        assert_eq!(accounts.permission(None, &half).await.unwrap(), None);
        assert!(!git.repos().unwrap().contains(&half));
        // One whose import got further is as it says.
        let done = git.create_repo("old", "done").await.unwrap();
        assert_eq!(accounts.adopt(git).await.unwrap(), 1);
        let mark = git.repositories.find(&done).unwrap().join("plektaro-unsettled");
        std::fs::write(&mark, "").unwrap();
        assert_eq!(accounts.adopt(git).await.unwrap(), 0);
        assert!(!mark.exists() && git.repos().unwrap().contains(&done));
    }

    #[tokio::test]
    async fn who_may_do_what_in_sqlite() {
        let root = folder("sqlite");
        let accounts = Accounts::connect(&root, None).await.unwrap();
        let git = Workspace::open(root.join("repos")).unwrap().git().unwrap();
        exercise(&accounts, &git).await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Against PostgreSQL, if `PLEKTARO_TEST_DATABASE_URL` names one; it empties the tables first.
    #[tokio::test]
    async fn who_may_do_what_in_postgres() {
        let Ok(url) = std::env::var("PLEKTARO_TEST_DATABASE_URL") else {
            eprintln!("skipped: PLEKTARO_TEST_DATABASE_URL is not set");
            return;
        };
        let root = folder("postgres");
        let _one = crate::database::POSTGRES_TESTS.lock().await;
        let accounts = Accounts::connect(&root, Some(&url)).await.unwrap();
        let Database::Postgres(pool) = accounts.database() else { panic!("not PostgreSQL") };
        sqlx::query("DELETE FROM plektaro_repos").execute(pool).await.unwrap();
        sqlx::query("DELETE FROM plektaro_accounts").execute(pool).await.unwrap();
        let git = Workspace::open(root.join("repos")).unwrap().git().unwrap();
        exercise(&accounts, &git).await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
