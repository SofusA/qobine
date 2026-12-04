alter table credentials add column disconnect_password text;

update credentials
set disconnect_password = (select disconnect_password from configuration where rowid = 1)
where rowid = 1;

alter table configuration rename to configuration_old;

create table configuration (
    volume real
);

insert into configuration (rowid, volume)
select rowid, volume
from configuration_old;

drop table configuration_old;
