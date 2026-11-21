SELECT count(*) FROM cities;
SELECT country, count(*), sum(population) FROM cities GROUP BY country ORDER BY country;
SELECT c.name, k.continent FROM cities c JOIN countries k ON c.country = k.code WHERE c.population > 1000000 ORDER BY c.population DESC;
SELECT printf('%.3f', avg(population) / 1e6) FROM cities;
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 8) SELECT group_concat(i * i, ',') FROM n;
SELECT name FROM cities WHERE country = 'CQ' AND name LIKE '%o%' ORDER BY name;
